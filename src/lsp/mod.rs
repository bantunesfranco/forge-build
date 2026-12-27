//! The language server for `project.toml`. It computes on the text alone: no
//! program is run and no file is read or written.

pub mod completion;
pub mod definition;
pub mod document;
pub mod hover;
pub mod schema;
pub mod text;
pub mod texts;
