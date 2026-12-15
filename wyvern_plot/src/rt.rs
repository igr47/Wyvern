//! Real-time post-processing, run on the polling thread (never on the UI thread):
//! resample -> history window -> KEEP. Candle bucketing happens in `data.rs`.

use crate::data::{Data, Series};
use crate::spec::{RtSpec, Sampling};
use wyvern_parse::ast::SampleMethod;

pub fn postprocess(rt: &RtSpec, series: &mut [Series]) {
    for s in series {
        match &mut s.data {
            Data::Xy { x, y, s: sz, .. } => {
                if let (Some(sm), true) = (rt.sampling, sz.is_empty()) {
                    resample(x, y, &sm);
                }
                let start = start_index(x, rt);
                for v in [&mut *x, &mut *y, sz] {
                    drop_front(v, start);
                }
            }
            Data::Candles { t, o, h, l, c } => {
                let start = start_index(t, rt);
                for v in [t, o, h, l, c] {
                    drop_front(v, start);
                }
            }
            Data::Range { x, y, lo, hi, .. } => {
                let start = start_index(x, rt);
                for v in [x, y, lo, hi] {
                    drop_front(v, start);
                }
            }
            // whole-sample shapes: nothing to trim by time
            Data::Hist { .. } | Data::Boxes { .. } | Data::Pie { .. } | Data::Grid { .. } => {}
        }
    }
}

fn start_index(x: &[f64], rt: &RtSpec) -> usize {
    let mut start = x.len().saturating_sub(rt.keep.unwrap_or(usize::MAX));
    if let (Some(w), Some(last)) = (rt.window, x.last()) {
        let cut = last - w;
        start = start.max(x.iter().position(|v| *v >= cut).unwrap_or(x.len()));
    }
    start
}

fn drop_front(v: &mut Vec<f64>, n: usize) {
    if n >= v.len() {
        if n > 0 { v.clear() }
    } else if n > 0 {
        v.drain(..n);
    }
}

fn resample(x: &mut Vec<f64>, y: &mut Vec<f64>, sm: &Sampling) {
    if (sm.every.is_none() && sm.window.is_none()) || matches!(sm.method, SampleMethod::None) {
        return;
    }
    let n = x.len();
    let key = |i: usize| -> i64 {
        match (sm.every, sm.window) {
            (Some(e), _) => (i / e.max(1)) as i64,
            (None, Some(w)) => (x[i] / w).floor() as i64,
            _ => i as i64,
        }
    };
    let (mut nx, mut ny) = (Vec::new(), Vec::new());
    let mut i = 0;
    while i < n {
        let k = key(i);
        let mut j = i + 1;
        while j < n && key(j) == k {
            j += 1;
        }
        let g = &y[i..j];
        let (gx, gy) = match sm.method {
            SampleMethod::First | SampleMethod::Nth | SampleMethod::None => (x[i], y[i]),
            SampleMethod::Last => (x[j - 1], y[j - 1]),
            SampleMethod::Max => (x[j - 1], g.iter().copied().fold(f64::NEG_INFINITY, f64::max)),
            SampleMethod::Min => (x[j - 1], g.iter().copied().fold(f64::INFINITY, f64::min)),
            SampleMethod::Average => (x[j - 1], g.iter().sum::<f64>() / g.len() as f64),
        };
        nx.push(gx);
        ny.push(gy);
        i = j;
    }
    *x = nx;
    *y = ny;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{Data, Series};
    use crate::spec::Draw;

    fn xy(n: usize) -> Series {
        Series {
            name: "s".into(), draw: Draw::Line, secondary: false, color: [0; 3], width: 1.0, opacity: 1.0, size: 1.0,
            facet: String::new(), frame: String::new(),
            data: Data::Xy { x: (0..n).map(|i| i as f64).collect(), y: (0..n).map(|i| (i * 10) as f64).collect(), s: vec![], cats: vec![] },
        }
    }
    fn rt(window: Option<f64>, keep: Option<usize>, sampling: Option<Sampling>) -> RtSpec {
        RtSpec { refresh: std::time::Duration::from_secs(1), window, keep, bucket: None, sampling }
    }
    fn xs(s: &Series) -> Vec<f64> {
        match &s.data { Data::Xy { x, .. } => x.clone(), _ => unreachable!() }
    }

    #[test]
    fn window_and_keep_trim_the_front() {
        let mut v = vec![xy(100)];
        postprocess(&rt(Some(9.0), None, None), &mut v);
        assert_eq!(xs(&v[0]).first(), Some(&90.0)); // last x = 99, window 9 -> x >= 90
        let mut v = vec![xy(100)];
        postprocess(&rt(Some(50.0), Some(5), None), &mut v);
        assert_eq!(xs(&v[0]), vec![95.0, 96.0, 97.0, 98.0, 99.0]); // tighter limit wins
    }

    #[test]
    fn sampling_every_n() {
        let mut v = vec![xy(10)];
        let sm = Sampling { method: SampleMethod::Average, every: Some(5), window: None };
        postprocess(&rt(None, None, Some(sm)), &mut v);
        match &v[0].data {
            Data::Xy { x, y, .. } => { assert_eq!(x, &vec![4.0, 9.0]); assert_eq!(y, &vec![20.0, 70.0]); }
            _ => unreachable!(),
        }
    }
}



