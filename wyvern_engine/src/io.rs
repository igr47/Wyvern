//! CSV / TSV import: header detection, schema inference, chunked parsing.
//! Rows are produced in partition-sized chunks so a file never has to fit in memory.

use crate::bail;
use crate::cast::cast_value;
use crate::error::{EngineError, Result};
use std::path::PathBuf;
use wyvern_parse::ast::FileSpec;
use wyvern_storage::temporal;
use wyvern_storage::types::parse_uuid;
use wyvern_storage::{Column, DataType, Value, PARTITION_ROWS};

pub struct CsvFile {
    path: PathBuf,
    delim: u8,
    pub header: bool,
    pub names: Vec<String>,
}

fn is_null_token(s: &str) -> bool {
    s.is_empty() || s == "NULL"
}

fn typed_looking(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty()
        && (s.parse::<f64>().is_ok()
            || temporal::parse_date(s).is_some()
            || s.eq_ignore_ascii_case("true")
            || s.eq_ignore_ascii_case("false"))
}

impl CsvFile {
    pub fn open(spec: &FileSpec) -> Result<CsvFile> {
        let path = PathBuf::from(spec.path.as_ref());
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let format = spec.format.map(|f| f.to_ascii_lowercase()).unwrap_or_else(|| match ext.as_str() {
            "tsv" => "tsv".into(),
            "csv" | "txt" | "" => "csv".into(),
            other => other.to_string(),
        });
        if format != "csv" && format != "tsv" {
            bail!("unsupported file format `{format}` (supported: csv, tsv)");
        }
        let delim = match &spec.delimiter {
            Some(d) => *d.as_bytes().first().ok_or_else(|| EngineError::msg("DELIMITER must not be empty"))?,
            None if format == "tsv" => b'\t',
            None => b',',
        };
        let mut f = CsvFile { path, delim, header: false, names: vec![] };
        let mut rdr = f.reader()?;
        let mut rec = csv::StringRecord::new();
        let mut first: Option<Vec<String>> = None;
        let mut second_exists = false;
        if rdr.read_record(&mut rec).map_err(csv_err)? {
            first = Some(rec.iter().map(|s| s.to_string()).collect());
            second_exists = rdr.read_record(&mut rec).map_err(csv_err)?;
        }
        let Some(first) = first else { bail!("file `{}` is empty", f.path.display()) };
        f.header = match spec.header {
            Some(h) => h,
            None => !second_exists || !first.iter().any(|s| typed_looking(s)),
        };
        f.names = if f.header {
            let mut seen: Vec<String> = Vec::new();
            first
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let mut name = if n.trim().is_empty() { format!("column{}", i + 1) } else { n.trim().to_string() };
                    while seen.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
                        name.push('_');
                    }
                    seen.push(name.clone());
                    name
                })
                .collect()
        } else {
            (1..=first.len()).map(|i| format!("column{i}")).collect()
        };
        Ok(f)
    }

    fn reader(&self) -> Result<csv::Reader<std::fs::File>> {
        csv::ReaderBuilder::new()
            .delimiter(self.delim)
            .has_headers(false)
            .flexible(true)
            .from_path(&self.path)
            .map_err(|e| EngineError::msg(format!("cannot open `{}`: {e}", self.path.display())))
    }

    /// Full pass over the file choosing the narrowest type every value fits.
    pub fn infer_types(&self) -> Result<Vec<DataType>> {
        #[derive(Clone)]
        struct Flags { seen: bool, b: bool, i: bool, f: bool, d: bool, dt: bool, u: bool }
        let n = self.names.len();
        let mut fl = vec![Flags { seen: false, b: true, i: true, f: true, d: true, dt: true, u: true }; n];
        let mut rdr = self.reader()?;
        let mut rec = csv::StringRecord::new();
        let mut first = true;
        while rdr.read_record(&mut rec).map_err(csv_err)? {
            if first && self.header {
                first = false;
                continue;
            }
            first = false;
            for (j, s) in rec.iter().enumerate().take(n) {
                if is_null_token(s) {
                    continue;
                }
                let t = s.trim();
                let f = &mut fl[j];
                f.seen = true;
                if f.b { f.b = t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("false"); }
                if f.i { f.i = t.parse::<i64>().is_ok(); }
                if f.f { f.f = t.parse::<f64>().is_ok(); }
                if f.d { f.d = temporal::parse_date(t).is_some(); }
                if f.dt { f.dt = temporal::parse_datetime(t).is_some(); }
                if f.u { f.u = parse_uuid(t).is_some(); }
            }
        }
        Ok(fl
            .iter()
            .map(|f| {
                if !f.seen { DataType::Text }
                else if f.b { DataType::Bool }
                else if f.i { DataType::Int }
                else if f.f { DataType::Float }
                else if f.d { DataType::Date }
                else if f.dt { DataType::DateTime }
                else if f.u { DataType::Uuid }
                else { DataType::Text }
            })
            .collect())
    }

    /// Streams the data rows as column chunks of at most `PARTITION_ROWS` rows.
    pub fn chunks(&self, types: Vec<DataType>) -> Result<CsvChunks> {
        if types.len() != self.names.len() {
            bail!("file has {} columns but {} were expected", self.names.len(), types.len());
        }
        Ok(CsvChunks {
            rdr: self.reader()?,
            names: self.names.clone(),
            types,
            skip_header: self.header,
            row: 0,
            done: false,
        })
    }
}

fn csv_err(e: csv::Error) -> EngineError {
    EngineError::msg(format!("csv error: {e}"))
}

pub struct CsvChunks {
    rdr: csv::Reader<std::fs::File>,
    names: Vec<String>,
    types: Vec<DataType>,
    skip_header: bool,
    row: usize,
    done: bool,
}

fn parse_field(s: &str, ty: DataType) -> Result<Value> {
    if is_null_token(s) {
        return Ok(Value::Null);
    }
    match ty.canonical() {
        DataType::Text => Ok(Value::Text(s.to_string())),
        DataType::Int => match s.trim().parse::<i64>() {
            Ok(i) => Ok(Value::Int(i)),
            Err(_) => cast_value(Value::Text(s.to_string()), ty),
        },
        DataType::Float => match s.trim().parse::<f64>() {
            Ok(f) if !matches!(ty, DataType::Decimal { .. }) => Ok(Value::Float(f)),
            _ => cast_value(Value::Text(s.to_string()), ty),
        },
        _ => cast_value(Value::Text(s.to_string()), ty),
    }
}

impl Iterator for CsvChunks {
    type Item = Result<Vec<Column>>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let mut cols: Vec<Column> = self.types.iter().map(|t| Column::with_capacity(*t, 1024)).collect();
        let mut rec = csv::StringRecord::new();
        let mut n = 0;
        while n < PARTITION_ROWS {
            match self.rdr.read_record(&mut rec) {
                Err(e) => return Some(Err(csv_err(e))),
                Ok(false) => {
                    self.done = true;
                    break;
                }
                Ok(true) => {}
            }
            if self.skip_header {
                self.skip_header = false;
                continue;
            }
            self.row += 1;
            for (j, col) in cols.iter_mut().enumerate() {
                let s = rec.get(j).unwrap_or("");
                let v = match parse_field(s, self.types[j]) {
                    Ok(v) => v,
                    Err(e) => {
                        return Some(Err(EngineError::msg(format!(
                            "row {}, column `{}`: {e}",
                            self.row, self.names[j]
                        ))))
                    }
                };
                if let Err(e) = col.push(v) {
                    return Some(Err(EngineError::msg(e)));
                }
            }
            n += 1;
        }
        if n == 0 { None } else { Some(Ok(cols)) }
    }
}

