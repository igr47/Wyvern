//! Real-time plots: a *polling thread* re-runs the query, prepares the series and
//! pushes them to a *viewer*. The caller's thread is never blocked and never owns a
//! window, so a shell prompt or a host program keeps running while charts update.
//!
//! The viewer is either
//! * `Backend::Process` (default when `maybe_run_viewer()` is wired): the window runs
//!   in a child process (`current_exe --wyvern-plot-viewer`), fed over a pipe.
//!   Works on every OS (macOS demands the UI loop on a main thread), isolates GUI
//!   crashes, allows any number of windows, and closing one can never end the host.
//! * `Backend::Thread`: the window runs on a dedicated thread of this process
//!   (Windows / Linux only).

use crate::data::{prepare, Prepared};
use crate::error::{PlotError, Result};
use crate::frame::Frame;
use crate::spec::{PlotSpec, ViewSpec};
use crate::viewer::{self, Waker};
use serde::{Deserialize, Serialize};
use std::io::{BufWriter, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(crate) const VIEWER_ARG: &str = "--wyvern-plot-viewer";
pub(crate) static HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Supplies fresh data on every poll: one `Frame` per entry of `ast::Plot::relations()`.
/// Return `Err(PlotError::Stopped)` when the source is gone to end the plot quietly.
pub trait DataProvider: Send + 'static {
    fn fetch(&mut self) -> Result<Vec<Frame>>;
}

impl<F: FnMut() -> Result<Vec<Frame>> + Send + 'static> DataProvider for F {
    fn fetch(&mut self) -> Result<Vec<Frame>> {
        self()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Auto,
    Thread,
    Process,
}

#[derive(Clone, Debug)]
pub struct RealtimeOptions {
    pub backend: Backend,
    /// Line series are min/max-decimated to about this many points before drawing.
    pub max_points: usize,
    pub title: Option<String>,
}
impl Default for RealtimeOptions {
    fn default() -> Self {
        RealtimeOptions { backend: Backend::Auto, max_points: 4000, title: None }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Msg {
    Init { view: ViewSpec, title: String },
    Data(Prepared),
    /// Non-fatal problem (e.g. the query failed this round); polling continues.
    Status(String),
    /// Nothing changed; also lets the sender notice a closed window.
    Tick,
    Close,
}

/// Dropping the handle does **not** stop the plot (fire-and-forget); call `stop()`
/// or close the window. `wait()` blocks until the window is closed.
pub struct PlotHandle {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}
impl PlotHandle {
    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
    }
    pub fn is_running(&self) -> bool {
        self.join.as_ref().map_or(false, |j| !j.is_finished())
    }
    pub fn wait(mut self) {
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

enum Sink {
    Local(mpsc::Sender<Msg>, Waker),
    Pipe(BufWriter<ChildStdin>),
}
impl Sink {
    /// `false` = the viewer is gone.
    fn send(&mut self, m: Msg) -> bool {
        match self {
            Sink::Local(tx, w) => {
                let ok = tx.send(m).is_ok();
                if ok {
                    viewer::wake(w);
                }
                ok
            }
            Sink::Pipe(p) => match bincode::serialize(&m) {
                Ok(b) => p.write_all(&(b.len() as u32).to_le_bytes()).and_then(|_| p.write_all(&b)).and_then(|_| p.flush()).is_ok(),
                Err(_) => true,
            },
        }
    }
}

pub(crate) fn read_msg(r: &mut impl Read) -> std::io::Result<Msg> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let mut buf = vec![0u8; u32::from_le_bytes(len) as usize];
    r.read_exact(&mut buf)?;
    bincode::deserialize(&buf).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

pub fn spawn_realtime(spec: PlotSpec, provider: impl DataProvider, opts: RealtimeOptions) -> Result<PlotHandle> {
    if !spec.realtime {
        return Err(PlotError::Spec("spawn_realtime needs a PLOT REALTIME statement".into()));
    }
    let backend = match opts.backend {
        Backend::Auto if HOOK_INSTALLED.load(Relaxed) => Backend::Process,
        Backend::Auto | Backend::Thread if cfg!(target_os = "macos") => {
            return Err(PlotError::Unsupported("on macOS the window needs its own process: call `wyvern_plot::maybe_run_viewer()` first thing in main()".into()))
        }
        Backend::Auto => Backend::Thread,
        b => b,
    };
    let title = opts.title.clone().unwrap_or_else(|| if spec.view.title.is_empty() { "WyvernQL plot".into() } else { spec.view.title.clone() });
    let (view, size) = (spec.view.clone(), spec.view.size);

    let mut child: Option<Child> = None;
    let sink = match backend {
        Backend::Thread => {
            let (tx, rx) = mpsc::channel();
            let waker: Waker = Waker::default();
            let w2 = waker.clone();
            thread::Builder::new().name("wyvern-plot-gui".into()).spawn(move || {
                if let Err(e) = viewer::run(rx, w2, view, title, size, true) {
                    eprintln!("wyvern plot window: {e}");
                }
            })?;
            Sink::Local(tx, waker)
        }
        _ => {
            let exe = std::env::current_exe()?;
            let mut c = Command::new(exe).arg(VIEWER_ARG).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::inherit()).spawn()?;
            let stdin = c.stdin.take().ok_or_else(|| PlotError::Render("viewer stdin unavailable".into()))?;
            let mut sink = Sink::Pipe(BufWriter::new(stdin));
            sink.send(Msg::Init { view, title });
            child = Some(c);
            sink
        }
    };

    let stop = Arc::new(AtomicBool::new(false));
    let (stop2, spec) = (stop.clone(), Arc::new(spec));
    let join = thread::Builder::new()
        .name("wyvern-plot-poll".into())
        .spawn(move || poll_loop(spec, Box::new(provider), sink, child, stop2, opts.max_points.max(64)))?;
    Ok(PlotHandle { stop, join: Some(join) })
}

fn poll_loop(spec: Arc<PlotSpec>, mut provider: Box<dyn DataProvider>, mut sink: Sink, child: Option<Child>, stop: Arc<AtomicBool>, max_points: usize) {
    let mut last_fp = Vec::new();
    let mut last_save: Vec<Instant> = spec.saves.iter().map(|_| Instant::now()).collect();
    let mut next = Instant::now();
    let mut first = true;
    while !stop.load(Relaxed) {
        let step = provider.fetch().and_then(|frames| prepare(&spec, &frames, max_points));
        let alive = match step {
            Ok(prep) => {
                for (i, sv) in spec.saves.iter().enumerate() {
                    if sv.every.map_or(false, |e| last_save[i].elapsed() >= e) {
                        last_save[i] = Instant::now();
                        if let Err(e) = crate::static_plot::render(&spec, &prep, sv) {
                            sink.send(Msg::Status(format!("snapshot failed: {e}")));
                        }
                    }
                }
                let fp = prep.fingerprint();
                if fp != last_fp {
                    last_fp = fp;
                    sink.send(Msg::Data(prep))
                } else {
                    sink.send(Msg::Tick)
                }
            }
            Err(PlotError::Stopped) if first => {
                sink.send(Msg::Status("data source ended before the first sample".into()));
                // keep polling so the window stays open and the user sees the message
                true
            }
            Err(PlotError::Stopped) => break,
            Err(e) => sink.send(Msg::Status(e.to_string())),
        };
        if !alive {
            break;
        }
        next += spec.rt.refresh;
        if next < Instant::now() {
            next = Instant::now(); // fell behind: don't burst
        }
        while !stop.load(Relaxed) {
            let now = Instant::now();
            if now >= next {
                break;
            }
            thread::sleep((next - now).min(Duration::from_millis(100)));
        }
    }
    sink.send(Msg::Close);
    if let Some(mut c) = child {
        drop(sink); // closes the pipe
        let _ = c.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{Data, Series};
    use crate::spec::Draw;

    #[test]
    fn wire_roundtrip() {
        let s = Series {
            name: "a".into(), draw: Draw::Candles, secondary: false, color: [1, 2, 3], width: 1.0, opacity: 1.0, size: 1.0,
            facet: String::new(), frame: String::new(),
            data: Data::Candles { t: vec![1.0], o: vec![2.0], h: vec![3.0], l: vec![1.0], c: vec![2.5] },
        };
        let msg = Msg::Data(Prepared { series: vec![s], x_time: true });
        let b = bincode::serialize(&msg).unwrap();
        let mut framed = (b.len() as u32).to_le_bytes().to_vec();
        framed.extend(b);
        match read_msg(&mut framed.as_slice()).unwrap() {
            Msg::Data(p) => assert!(p.x_time && p.series[0].name == "a"),
            _ => panic!("wrong variant"),
        }
        // a closed pipe is an error, not a hang
        assert!(read_msg(&mut [].as_slice()).is_err());
    }
}


