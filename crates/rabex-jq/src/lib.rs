//! Run [jq](https://jqlang.org) queries over Unity serialized objects.
//!
//! The engine is [`QueryRunner`]: compile a query once, then [`exec`](QueryRunner::exec) it over
//! object values. On top of stock jq (via [jaq](https://github.com/01mf02/jaq)) it adds a native
//! **`deref`** filter that follows a PPtr to its target object through an [`Environment`], native
//! **`path`** and **`script_name`**, plus the convenience definitions in `defs.jq` (`go`,
//! `transform`, `parent`, `children`, `components`, `scripts`, …).
//!
//! Values fed to a query should first be [`enrich`]ed: that rewrites raw `{m_FileID, m_PathID}`
//! PPtrs into the qualified `{file, path_id, class_id, …}` shape `deref` consumes, and tags the
//! object with `_self` / `_type`. See [`enrich`] for exactly what it adds.
//!
//! ```no_run
//! # use rabex_env::Environment;
//! # use rabex_env::rabex::objects::pptr::PathId;
//! # fn f(env: &Environment, mut value: rabex_jq::jaq_json::Val, file: &rabex_env::handle::SerializedFileHandle<'_>, path: &str, path_id: PathId) -> anyhow::Result<()> {
//! use rabex_jq::{QueryCtx, QueryRunner};
//!
//! let ctx = QueryCtx::new(env)?;
//! ctx.enrich(&mut value, path, path_id, file, None)?;
//!
//! let runner = QueryRunner::new("go | path")?;
//! for out in runner.exec(&ctx, value)? {
//!     println!("{out}");
//! }
//! # Ok(()) }
//! ```
//!
//! [`Environment`]: rabex_env::Environment

mod enrich;
mod paths;
mod pptr;
mod query;
mod scenes;

// Re-exported so downstream crates name the exact same `Val` type (incl. the `sync` feature).
pub use jaq_json;

pub use enrich::{Enrich, enrich};
pub use pptr::{QualifiedPPtr, QualifyOptions, qualify_pptrs};
pub use query::{QueryCtx, QueryRunner};
pub use scenes::SceneIndex;
