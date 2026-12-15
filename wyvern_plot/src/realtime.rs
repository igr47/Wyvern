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
//!
//! `CONTROLS (...)` widgets live in the window. A change travels back to the polling
//! thread (a second pipe in the process back end, a shared struct in the thread back
//! end), is validated against the control's spec, and wakes the poll loop so the query
//! re-runs at once with the new values (`DataProvider::fetch_with`).

use crate::data::{prepare, Prepared};
use crate::error::{PlotError, Result};
use crate::frame::Frame;
use crate::params::{ControlSpec, ParamValue, Params};
use crate::spec::{PlotSpec, ViewSpec};
use crate::viewer::{self, Waker};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io::{BufReader, BufWriter, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(crate) const VIEWER_ARG: &str = "--wyvern-plot-viewer";
pub(crate) static HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Supplies fresh data on every poll: one `Frame` per entry of `ast::Plot::relations()`.
/// Return `Err(PlotError::Stopped)` when the source is gone to end the plot quietly.
pub trait DataProvider: Send + 'static {
    fn fetch(&mut self) -> Result<Vec<Frame>>;

    /// Called instead of `fetch` on every poll. `params` holds the current value of every
    /// `CONTROLS` widget (by name); use `params.substitute(sql)` to put them into the
    /// query text. The default ignores them, so providers without controls keep working.
    fn fetch_with(&mut self, _params: &Params) -> Result<Vec<Frame>> {
        self.fetch()
    }
}

impl<F: FnMut() -> Result<Vec<Frame>> + Send + 'static> DataProvider for F {
    fn fetch(&mut self) -> Result<Vec<Frame>> {
        self()
    }
}

impl DataProvider for Box<dyn DataProvider> {
    fn fetch(&mut self) -> Result<Vec<Frame>> {
        (**self).fetch()
    }
    fn fetch_with(&mut self, params: &Params) -> Result<Vec<Frame>> {
        (**self).fetch_with(params)
    }
}

/// Provider for plots with `CONTROLS`: the closure receives the current control values.
///
/// ```ignore
/// spawn_realtime(spec, Parameterized(move |p: &Params| engine.run(&p.substitute(&template))), opts)
/// ```
pub struct Parameterized<F>(pub F);

impl<F: FnMut(&Params) -> Result<Vec<Frame>> + Send + 'static> DataProvider for Parameterized<F> {
    fn fetch(&mut self) -> Result<Vec<Frame>> {
        (self.0)(&Params::new())
    }
    fn fetch_with(&mut self, params: &Params) -> Result<Vec<Frame>> {
        (self.0)(params)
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

/// Window -> host: a control was changed / pressed.
#[derive(Serialize, Deserialize, Debug)]
pub(crate) enum UiMsg {
    Set(String, ParamValue),
    Press(String),
}

/// Control values shared by the window side and the polling thread.
pub(crate) struct Shared {
    controls: Vec<ControlSpec>,
    params: Mutex<Params>,
    /// set when a control changed: the poll loop re-queries without waiting for `REFRESH`
    dirty: AtomicBool,
}
impl Shared {
    fn new(controls: Vec<ControlSpec>) -> Shared {
        let params = Params::from_controls(&controls);
        Shared { controls, params: Mutex::new(params), dirty: AtomicBool::new(false) }
    }
    pub(crate) fn apply(&self, m: UiMsg) {
        let (name, v, press) = match m {
            UiMsg::Set(n, v) => (n, v, false),
            UiMsg::Press(n) => (n, ParamValue::Num(0.0), true),
        };
        let changed = self.params.lock().map_or(false, |mut p| p.apply(&self.controls, &name, v, press));
        if changed {
            self.dirty.store(true, Relaxed);
        }
    }
    fn snapshot(&self) -> Params {
        self.params.lock().map(|p| p.clone()).unwrap_or_default()
    }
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
            Sink::Pipe(p) => write_msg(p, &m).is_ok(),
        }
    }
}

pub(crate) fn write_msg<T: Serialize>(w: &mut impl Write, m: &T) -> std::io::Result<()> {
    let b = bincode::serialize(m).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    w.write_all(&(b.len() as u32).to_le_bytes())?;
    w.write_all(&b)?;
    w.flush()
}

pub(crate) fn read_msg<T: DeserializeOwned>(r: &mut impl Read) -> std::io::Result<T> {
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

    let shared = Arc::new(Shared::new(view.controls.clone()));
    let mut child: Option<Child> = None;
    let sink = match backend {
        Backend::Thread => {
            let (tx, rx) = mpsc::channel();
            let waker: Waker = Waker::default();
            let w2 = waker.clone();
            let sh = shared.clone();
            let ui_tx: viewer::UiTx = Box::new(move |m| sh.apply(m));
            thread::Builder::new().name("wyvern-plot-gui".into()).spawn(move || {
                if let Err(e) = viewer::run(rx, w2, view, title, size, true, ui_tx) {
                    eprintln!("wyvern plot window: {e}");
                }
            })?;
            Sink::Local(tx, waker)
        }
        _ => {
            let exe = std::env::current_exe()?;
            let mut c = Command::new(exe).arg(VIEWER_ARG).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn()?;
            let stdin = c.stdin.take().ok_or_else(|| PlotError::Render("viewer stdin unavailable".into()))?;
            let mut sink = Sink::Pipe(BufWriter::new(stdin));
            sink.send(Msg::Init { view, title });
            // control changes come back over the child's stdout until the window closes
            if let Some(out) = c.stdout.take() {
                let sh = shared.clone();
                thread::Builder::new().name("wyvern-plot-ui".into()).spawn(move || {
                    let mut r = BufReader::new(out);
                    while let Ok(m) = read_msg::<UiMsg>(&mut r) {
                        sh.apply(m);
                    }
                })?;
            }
            child = Some(c);
            sink
        }
    };

    let stop = Arc::new(AtomicBool::new(false));
    let (stop2, spec) = (stop.clone(), Arc::new(spec));
    let join = thread::Builder::new()
        .name("wyvern-plot-poll".into())
        .spawn(move || poll_loop(spec, Box::new(provider), sink, child, stop2, opts.max_points.max(64), shared))?;
    Ok(PlotHandle { stop, join: Some(join) })
}

fn poll_loop(spec: Arc<PlotSpec>, mut provider: Box<dyn DataProvider>, mut sink: Sink, child: Option<Child>, stop: Arc<AtomicBool>, max_points: usize, shared: Arc<Shared>) {
    let mut last_fp = Vec::new();
    let mut last_save: Vec<Instant> = spec.saves.iter().map(|_| Instant::now()).collect();
    let mut next = Instant::now();
    let mut first = true;
    while !stop.load(Relaxed) {
        shared.dirty.store(false, Relaxed);
        let params = shared.snapshot();
        let step = provider.fetch_with(&params).and_then(|frames| prepare(&spec, &frames, max_points));
        let alive = match step {
            Ok(prep) => {
                first = false;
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
            if shared.dirty.load(Relaxed) {
                break; // a control changed: re-query now
            }
            thread::sleep((next - now).min(Duration::from_millis(50)));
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
        match read_msg::<Msg>(&mut framed.as_slice()).unwrap() {
            Msg::Data(p) => assert!(p.x_time && p.series[0].name == "a"),
            _ => panic!("wrong variant"),
        }
        // a closed pipe is an error, not a hang
        assert!(read_msg::<Msg>(&mut [].as_slice()).is_err());
    }

    #[test]
    fn ui_messages_roundtrip_and_apply() {
        let mut buf = Vec::new();
        write_msg(&mut buf, &UiMsg::Set("n".into(), ParamValue::Num(3.0))).unwrap();
        write_msg(&mut buf, &UiMsg::Press("go".into())).unwrap();
        let mut r = buf.as_slice();
        let ctl = |kind, name: &str| ControlSpec { kind, name: name.into(), label: name.into(), min: 0.0, max: 10.0, step: 1.0, default: ParamValue::Num(1.0), options: vec![] };
        let shared = Shared::new(vec![ctl(crate::params::CtlKind::Slider, "n"), ctl(crate::params::CtlKind::Button, "go")]);
        while let Ok(m) = read_msg::<UiMsg>(&mut r) {
            shared.apply(m);
        }
        let p = shared.snapshot();
        assert_eq!((p.f64("n"), p.f64("go")), (Some(3.0), Some(1.0)));
        assert!(shared.dirty.load(Relaxed));
    }
}

