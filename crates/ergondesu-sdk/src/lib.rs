//! Embedding API for trusted Rust hosts. In-process extensions share host privileges.
pub use codeforge_core::{
    CodeForgeEngine as Engine, ReviewOptions, dependencies, policy, semantic,
};
pub use codeforge_plugin as plugin;
pub use codeforge_protocol as protocol;
