use std::fmt;

#[derive(Debug)]
pub enum PlotError {
    /// The PLOT statement itself is invalid or combines unsupported options.
    Spec(String),
    /// The data does not fit the plot (unknown column, nothing numeric...).
    Data(String),
    /// Valid DataQL, but not implemented by this crate yet.
    Unsupported(String),
    Render(String),
    Io(std::io::Error),
    /// The data provider is gone (engine dropped): stop polling quietly.
    Stopped,
}

pub type Result<T> = std::result::Result<T, PlotError>;

impl fmt::Display for PlotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlotError::Spec(m) | PlotError::Data(m) | PlotError::Render(m) => f.write_str(m),
            PlotError::Unsupported(m) => write!(f, "not supported yet: {m}"),
            PlotError::Io(e) => write!(f, "{e}"),
            PlotError::Stopped => f.write_str("plot stopped"),
        }
    }
}
impl std::error::Error for PlotError {}
impl From<std::io::Error> for PlotError {
    fn from(e: std::io::Error) -> Self {
        PlotError::Io(e)
    }
}



