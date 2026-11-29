//! Row-level scalar functions. Add one by extending `lookup`, `arity`,
//! `return_type` and `eval_row`; no parser change is ever needed.

use crate::bail;
use crate::error::Result;
use std::sync::Arc;
use wyvern_storage::temporal::{self, MICROS_PER_DAY};
use wyvern_storage::{Column, DataType, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarFn {
    Abs, Round, Floor, Ceil, Sqrt, Exp, Ln, Log10, Log2, Pow, Sign,
    Upper, Lower, Length, Trim, Ltrim, Rtrim, Substr, Replace, Concat, Left, Right,
    StartsWith, EndsWith, Contains, Reverse, SplitPart,
    Coalesce, IfNull, NullIf, Greatest, Least, If,
    Year, Month, Day, Quarter, DayOfWeek, Hour, Minute, Second, DateTrunc, DateDiff, Now, Today,
}

use ScalarFn::*;

impl ScalarFn {
    pub fn lookup(name: &str) -> Option<ScalarFn> {
        Some(match name.to_ascii_lowercase().as_str() {
            "abs" => Abs,
            "round" => Round,
            "floor" => Floor,
            "ceil" | "ceiling" => Ceil,
            "sqrt" => Sqrt,
            "exp" => Exp,
            "ln" => Ln,
            "log" | "log10" => Log10,
            "log2" => Log2,
            "pow" | "power" => Pow,
            "sign" => Sign,
            "upper" | "ucase" => Upper,
            "lower" | "lcase" => Lower,
            "length" | "len" | "char_length" => Length,
            "trim" => Trim,
            "ltrim" => Ltrim,
            "rtrim" => Rtrim,
            "substr" | "substring" => Substr,
            "replace" => Replace,
            "concat" => Concat,
            "left" => Left,
            "right" => Right,
            "starts_with" | "startswith" => StartsWith,
            "ends_with" | "endswith" => EndsWith,
            "contains" => Contains,
            "reverse" => Reverse,
            "split_part" => SplitPart,
            "coalesce" => Coalesce,
            "ifnull" | "nvl" => IfNull,
            "nullif" => NullIf,
            "greatest" => Greatest,
            "least" => Least,
            "if" | "iff" => If,
            "year" => Year,
            "month" => Month,
            "day" | "dayofmonth" => Day,
            "quarter" => Quarter,
            "dayofweek" | "dow" => DayOfWeek,
            "hour" => Hour,
            "minute" => Minute,
            "second" => Second,
            "date_trunc" => DateTrunc,
            "datediff" | "date_diff" => DateDiff,
            "now" | "current_timestamp" => Now,
            "today" | "current_date" => Today,
            _ => return None,
        })
    }

    /// (min, max) argument count; `usize::MAX` = variadic.
    pub fn arity(self) -> (usize, usize) {
        match self {
            Now | Today => (0, 0),
            Abs | Floor | Ceil | Sqrt | Exp | Ln | Log10 | Log2 | Sign | Upper | Lower | Length | Trim | Ltrim
            | Rtrim | Reverse | Year | Month | Day | Quarter | DayOfWeek | Hour | Minute | Second => (1, 1),
            Round => (1, 2),
            Pow | Left | Right | StartsWith | EndsWith | Contains | IfNull | NullIf | DateTrunc => (2, 2),
            Substr => (2, 3),
            Replace | SplitPart | If | DateDiff => (3, 3),
            Concat | Coalesce | Greatest | Least => (1, usize::MAX),
        }
    }

    /// Functions whose arguments must all share one type (binder inserts casts).
    pub fn unify_args(self) -> Option<std::ops::RangeFrom<usize>> {
        match self {
            Coalesce | IfNull | Greatest | Least | NullIf => Some(0..),
            If => Some(1..),
            _ => None,
        }
    }

    pub fn return_type(self, a: &[DataType]) -> Result<DataType> {
        let num = |t: DataType| -> Result<DataType> {
            if t.is_numeric() { Ok(t.canonical()) } else { bail!("{self:?} expects a numeric argument, got {t}") }
        };
        Ok(match self {
            Abs | Floor | Ceil => num(a[0])?,
            Round => {
                num(a[0])?;
                if a[0].canonical() == DataType::Int && a.len() == 1 { DataType::Int } else { a[0].canonical() }
            }
            Sqrt | Exp | Ln | Log10 | Log2 | Pow => {
                for t in a {
                    num(*t)?;
                }
                DataType::Float
            }
            Sign | Length | Year | Month | Day | Quarter | DayOfWeek | Hour | Minute | Second | DateDiff => DataType::Int,
            Upper | Lower | Trim | Ltrim | Rtrim | Substr | Replace | Concat | Left | Right | Reverse | SplitPart => {
                DataType::Text
            }
            StartsWith | EndsWith | Contains => DataType::Bool,
            Coalesce | IfNull | NullIf | Greatest | Least => a[0],
            If => a[1],
            DateTrunc => match a[1] {
                DataType::Date | DataType::DateTime => a[1],
                t => bail!("date_trunc expects a DATE or DATETIME, got {t}"),
            },
            Now => DataType::DateTime,
            Today => DataType::Date,
        })
    }

    fn strict(self) -> bool {
        !matches!(self, Coalesce | IfNull | NullIf | Greatest | Least | If | Concat)
    }

    pub fn call(self, args: &[Arc<Column>], rows: usize, ty: DataType) -> Result<Column> {
        let mut out = Column::with_capacity(ty, rows);
        let mut buf: Vec<Value> = Vec::with_capacity(args.len());
        for i in 0..rows {
            buf.clear();
            buf.extend(args.iter().map(|c| c.get(i)));
            let v = if self.strict() && buf.iter().any(|v| v.is_null()) { Value::Null } else { self.eval_row(&buf)? };
            out.push(v).map_err(crate::error::EngineError::msg)?;
        }
        Ok(out)
    }

    fn eval_row(self, a: &[Value]) -> Result<Value> {
        use Value as V;
        let f = |v: &Value| v.as_f64().unwrap_or(f64::NAN);
        let text = |v: &Value| match v {
            V::Text(s) => s.clone(),
            other => other.to_string(),
        };
        let int = |v: &Value| -> Result<i64> {
            match v {
                V::Int(i) => Ok(*i),
                V::Float(x) => Ok(*x as i64),
                o => bail!("expected an integer, got {o}"),
            }
        };
        Ok(match self {
            Abs => match &a[0] {
                V::Int(i) => V::Int(i.checked_abs().ok_or_else(|| crate::error::EngineError::msg("integer overflow"))?),
                v => V::Float(f(v).abs()),
            },
            Round => {
                let d = if a.len() > 1 { int(&a[1])? } else { 0 };
                match &a[0] {
                    V::Int(i) if d >= 0 => V::Int(*i),
                    v => {
                        let m = 10f64.powi(d as i32);
                        let r = (f(v) * m).round() / m;
                        if matches!(v, V::Int(_)) { V::Int(r as i64) } else { V::Float(r) }
                    }
                }
            }
            Floor => match &a[0] { V::Int(i) => V::Int(*i), v => V::Float(f(v).floor()) },
            Ceil => match &a[0] { V::Int(i) => V::Int(*i), v => V::Float(f(v).ceil()) },
            Sqrt => { let x = f(&a[0]); if x < 0.0 { V::Null } else { V::Float(x.sqrt()) } }
            Exp => V::Float(f(&a[0]).exp()),
            Ln => { let x = f(&a[0]); if x <= 0.0 { V::Null } else { V::Float(x.ln()) } }
            Log10 => { let x = f(&a[0]); if x <= 0.0 { V::Null } else { V::Float(x.log10()) } }
            Log2 => { let x = f(&a[0]); if x <= 0.0 { V::Null } else { V::Float(x.log2()) } }
            Pow => V::Float(f(&a[0]).powf(f(&a[1]))),
            Sign => V::Int(match f(&a[0]) { x if x > 0.0 => 1, x if x < 0.0 => -1, _ => 0 }),
            Upper => V::Text(text(&a[0]).to_uppercase()),
            Lower => V::Text(text(&a[0]).to_lowercase()),
            Length => V::Int(text(&a[0]).chars().count() as i64),
            Trim => V::Text(text(&a[0]).trim().to_string()),
            Ltrim => V::Text(text(&a[0]).trim_start().to_string()),
            Rtrim => V::Text(text(&a[0]).trim_end().to_string()),
            Reverse => V::Text(text(&a[0]).chars().rev().collect()),
            Substr => {
                let chars: Vec<char> = text(&a[0]).chars().collect();
                let start = int(&a[1])?;
                let end = if a.len() > 2 { start.saturating_add(int(&a[2])?) } else { i64::MAX };
                let from = start.max(1);
                let to = end.min(chars.len() as i64 + 1);
                if to <= from { V::Text(String::new()) } else { V::Text(chars[(from - 1) as usize..(to - 1) as usize].iter().collect()) }
            }
            Replace => V::Text(text(&a[0]).replace(&text(&a[1]), &text(&a[2]))),
            Concat => V::Text(a.iter().filter(|v| !v.is_null()).map(text).collect()),
            Left => { let n = int(&a[1])?.max(0) as usize; V::Text(text(&a[0]).chars().take(n).collect()) }
            Right => {
                let s: Vec<char> = text(&a[0]).chars().collect();
                let n = (int(&a[1])?.max(0) as usize).min(s.len());
                V::Text(s[s.len() - n..].iter().collect())
            }
            StartsWith => V::Bool(text(&a[0]).starts_with(&text(&a[1]))),
            EndsWith => V::Bool(text(&a[0]).ends_with(&text(&a[1]))),
            Contains => V::Bool(text(&a[0]).contains(&text(&a[1]))),
            SplitPart => {
                let n = int(&a[2])?;
                let s = text(&a[0]);
                let d = text(&a[1]);
                V::Text(if n < 1 { String::new() } else { s.split(d.as_str()).nth(n as usize - 1).unwrap_or("").to_string() })
            }
            Coalesce | IfNull => a.iter().find(|v| !v.is_null()).cloned().unwrap_or(V::Null),
            NullIf => {
                if !a[0].is_null() && a[0].sql_cmp(&a[1]) == Some(std::cmp::Ordering::Equal) { V::Null } else { a[0].clone() }
            }
            Greatest | Least => {
                let mut best: Option<&Value> = None;
                for v in a.iter().filter(|v| !v.is_null()) {
                    best = match best {
                        None => Some(v),
                        Some(b) => {
                            let o = v.total_cmp(b);
                            if (self == Greatest && o.is_gt()) || (self == Least && o.is_lt()) { Some(v) } else { Some(b) }
                        }
                    };
                }
                best.cloned().unwrap_or(V::Null)
            }
            If => if matches!(a[0], V::Bool(true)) { a[1].clone() } else { a[2].clone() },
            Year | Month | Day | Quarter | DayOfWeek | Hour | Minute | Second => {
                let (days, tod) = split_ts(&a[0])?;
                let (y, m, d) = temporal::civil_from_days(days);
                V::Int(match self {
                    Year => y,
                    Month => m as i64,
                    Day => d as i64,
                    Quarter => ((m - 1) / 3 + 1) as i64,
                    DayOfWeek => temporal::weekday(days) as i64,
                    Hour => tod / 3_600_000_000,
                    Minute => (tod / 60_000_000) % 60,
                    _ => (tod / 1_000_000) % 60,
                })
            }
            DateTrunc => {
                let unit = text(&a[0]).to_ascii_lowercase();
                let (days, tod) = split_ts(&a[1])?;
                let (y, m, d) = temporal::civil_from_days(days);
                let (nd, ntod) = match unit.as_str() {
                    "year" => (temporal::days_from_civil(y, 1, 1), 0),
                    "quarter" => (temporal::days_from_civil(y, ((m - 1) / 3) * 3 + 1, 1), 0),
                    "month" => (temporal::days_from_civil(y, m, 1), 0),
                    "week" => (days - ((temporal::weekday(days) as i64 + 6) % 7), 0),
                    "day" => (days, 0),
                    "hour" => (days, tod / 3_600_000_000 * 3_600_000_000),
                    "minute" => (days, tod / 60_000_000 * 60_000_000),
                    "second" => (days, tod / 1_000_000 * 1_000_000),
                    u => bail!("unknown date_trunc unit `{u}`"),
                };
                let _ = d;
                match &a[1] {
                    V::Date(_) if ntod == 0 => V::Date(nd as i32),
                    V::Date(_) => bail!("cannot truncate a DATE to `{unit}`"),
                    _ => V::DateTime(nd * MICROS_PER_DAY + ntod),
                }
            }
            DateDiff => {
                let unit = text(&a[0]).to_ascii_lowercase();
                let (d1, t1) = split_ts(&a[1])?;
                let (d2, t2) = split_ts(&a[2])?;
                let micros = (d2 - d1) * MICROS_PER_DAY + (t2 - t1);
                V::Int(match unit.as_str() {
                    "day" | "days" => micros.div_euclid(MICROS_PER_DAY),
                    "week" | "weeks" => micros.div_euclid(7 * MICROS_PER_DAY),
                    "hour" | "hours" => micros.div_euclid(3_600_000_000),
                    "minute" | "minutes" => micros.div_euclid(60_000_000),
                    "second" | "seconds" => micros.div_euclid(1_000_000),
                    "month" | "months" | "year" | "years" => {
                        let (y1, m1, _) = temporal::civil_from_days(d1);
                        let (y2, m2, _) = temporal::civil_from_days(d2);
                        let months = (y2 * 12 + m2 as i64) - (y1 * 12 + m1 as i64);
                        if unit.starts_with('y') { months / 12 } else { months }
                    }
                    u => bail!("unknown datediff unit `{u}`"),
                })
            }
            Now => {
                let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros() as i64).unwrap_or(0);
                V::DateTime(t)
            }
            Today => {
                let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros() as i64).unwrap_or(0);
                V::Date(t.div_euclid(MICROS_PER_DAY) as i32)
            }
        })
    }
}

/// (days since epoch, micros since midnight)
fn split_ts(v: &Value) -> Result<(i64, i64)> {
    match v {
        Value::Date(d) => Ok((*d as i64, 0)),
        Value::DateTime(t) => Ok((t.div_euclid(MICROS_PER_DAY), t.rem_euclid(MICROS_PER_DAY))),
        o => bail!("expected a DATE or DATETIME, got {o}"),
    }
}

