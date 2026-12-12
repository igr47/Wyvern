//! ML / analytics layer of DataQL (AST + algorithm registry).
//!
//! * `algo`   registry of algorithms (LightGBM for supervised, linfa & co. for the rest)
//! * `types`  small value types: tasks, metrics, splits, tuning spaces, pipelines ...
//! * `stmt`   the statements themselves (`MlStatement`)
//!
//! The matching parsers live in `parser::ml`.

/// Declares a keyword enum together with its case-insensitive name table.
/// `Variant => "canonical" | "synonym" | ...`; the first name is canonical.
/// Adding a variant or a synonym never touches a grammar.
macro_rules! name_enum {
    ($(#[$m:meta])* pub enum $name:ident { $($var:ident => $first:literal $(| $rest:literal)*),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($var),+ }
        impl $name {
            /// Canonical names, for error messages.
            pub const NAMES: &'static [&'static str] = &[$($first),+];
            pub fn from_name(s: &str) -> Option<Self> {
                let l = s.to_ascii_lowercase();
                match l.as_str() { $($first $(| $rest)* => Some(Self::$var),)+ _ => None }
            }
            pub fn as_str(self) -> &'static str { match self { $(Self::$var => $first),+ } }
        }
    };
}

pub mod algo;
pub mod stmt;
pub mod types;

pub use algo::{AlgoInfo, Algorithm, Backend, Family};
pub use stmt::*;
pub use types::*;
