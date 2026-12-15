use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};
use wyvern_engine::{Engine, Output, ResultSet, SharedEngine};

fn err(e: impl std::fmt::Display) -> PyErr { PyRuntimeError::new_err(e.to_string()) }

#[derive(Clone, Copy)]
enum Kind { Bool, Int, Float, Text }
fn kind(dt: &wyvern_engine::DataType) -> Kind {
    let n = format!("{dt:?}").to_ascii_lowercase();
    if n.contains("bool") { Kind::Bool }
    else if n.contains("int") { Kind::Int }
    else if n.contains("float") || n.contains("double") || n.contains("decimal") || dt.is_numeric() { Kind::Float }
    else { Kind::Text }
}

#[pyclass]
struct Result { rs: ResultSet }

impl Result {
    fn value(&self, py: Python<'_>, r: usize, c: usize) -> PyObject {
        let s = self.rs.columns[c].get(r).to_string();
        if s.eq_ignore_ascii_case("null") { return py.None(); }   // ASSUMPTION: NULL displays as "NULL"
        match kind(&self.rs.types[c]) {
            Kind::Bool  => (s.eq_ignore_ascii_case("true") || s == "1").into_pyobject(py).unwrap().to_owned().into_any().unbind(),
            Kind::Int   => s.parse::<i64>().map(|v| v.into_pyobject(py).unwrap().into_any().unbind()).unwrap_or_else(|_| s.into_pyobject(py).unwrap().into_any().unbind()),
            Kind::Float => s.parse::<f64>().map(|v| v.into_pyobject(py).unwrap().into_any().unbind()).unwrap_or_else(|_| s.into_pyobject(py).unwrap().into_any().unbind()),
            Kind::Text  => s.into_pyobject(py).unwrap().into_any().unbind(),
        }
    }
}

#[pymethods]
impl Result {
    #[getter] fn columns(&self) -> Vec<String> { self.rs.names.clone() }
    #[getter] fn types(&self) -> Vec<String> { self.rs.types.iter().map(|t| format!("{t:?}")).collect() }
    fn __len__(&self) -> usize { self.rs.rows }
    fn __str__(&self) -> String { self.rs.to_string() }

    /// list of tuples
    fn rows<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let out = PyList::empty(py);
        for r in 0..self.rs.rows {
            let cells: Vec<PyObject> = (0..self.rs.columns.len()).map(|c| self.value(py, r, c)).collect();
            out.append(PyTuple::new(py, cells)?)?;
        }
        Ok(out)
    }
    /// {"col": [values]}  ->  pandas.DataFrame(rs.to_columns())
    fn to_columns<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        for (c, name) in self.rs.names.iter().enumerate() {
            let col: Vec<PyObject> = (0..self.rs.rows).map(|r| self.value(py, r, c)).collect();
            d.set_item(name, col)?;
        }
        Ok(d)
    }
    /// [{"col": value}, ...]
    fn to_dicts<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let out = PyList::empty(py);
        for r in 0..self.rs.rows {
            let d = PyDict::new(py);
            for (c, name) in self.rs.names.iter().enumerate() { d.set_item(name, self.value(py, r, c))?; }
            out.append(d)?;
        }
        Ok(out)
    }
}

#[pyclass]
struct Db(SharedEngine);

#[pymethods]
impl Db {
    #[new] #[pyo3(signature = (path=None))]
    fn new(path: Option<&str>) -> PyResult<Self> {
        let e = match path { Some(p) if !p.is_empty() => Engine::open(p).map_err(err)?, _ => Engine::in_memory() };
        Ok(Db(SharedEngine::new(e)))
    }
    /// Runs a script; returns one text per statement. The GIL is released while it runs.
    fn execute(&self, py: Python<'_>, sql: &str) -> PyResult<Vec<String>> {
        let e = self.0.clone();
        py.allow_threads(move || e.execute(sql).map(|v| v.iter().map(Output::to_string).collect()))
            .map_err(err)
    }
    /// Rows of the last statement.
    fn query(&self, py: Python<'_>, sql: &str) -> PyResult<Result> {
        let e = self.0.clone();
        py.allow_threads(move || e.query(sql)).map(|rs| Result { rs }).map_err(err)
    }
    fn wait_plots(&self, py: Python<'_>) {
        let e = self.0.clone();
        py.allow_threads(move || e.wait_plots());
    }
}

#[pymodule]
fn wyvern(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Db>()?;
    m.add_class::<Result>()
}

