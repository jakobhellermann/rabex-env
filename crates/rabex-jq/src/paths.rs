//! Hierarchy paths for the `path` builtin, with one memoised [`Qualifier`] per file.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use rabex_env::Environment;
use rabex_env::component_path::ComponentPath;
use rabex_env::qualify::Qualifier;
use rabex_env::rabex::objects::pptr::PathId;
use rabex_env::rabex::typetree::TypeTreeProvider;
use rabex_env::resolver::EnvResolver;

/// Object-safe view of [`PathIndex`], so the jq data can hold it behind a shorter lifetime.
pub(crate) trait PathLookup {
    /// The component path of object `path_id` in `file`, or `None` if it isn't in the hierarchy.
    fn path(&self, file: &str, path_id: PathId) -> Result<Option<ComponentPath>>;
}

/// A file's qualifier, built on first use by whoever locks it first.
type QualifierSlot<'env, R, P> = Arc<Mutex<Option<Qualifier<'env, R, P>>>>;

pub(crate) struct PathIndex<'env, R, P> {
    env: &'env Environment<R, P>,
    qualifiers: Mutex<HashMap<String, QualifierSlot<'env, R, P>>>,
}

impl<'env, R, P> PathIndex<'env, R, P> {
    pub(crate) fn new(env: &'env Environment<R, P>) -> Self {
        PathIndex {
            env,
            qualifiers: Mutex::default(),
        }
    }
}

impl<R: EnvResolver, P: TypeTreeProvider> PathLookup for PathIndex<'_, R, P> {
    fn path(&self, file: &str, path_id: PathId) -> Result<Option<ComponentPath>> {
        // Only the slot lookup holds the map lock; loading the file and scanning its roots happen
        // under the file's own lock, so other files' lookups don't wait for it.
        let slot = Arc::clone(
            self.qualifiers
                .lock()
                .unwrap()
                .entry(file.to_owned())
                .or_default(),
        );
        let mut qualifier = slot.lock().unwrap();
        if qualifier.is_none() {
            let handle = self.env.load_serialized(file)?;
            *qualifier = Some(Qualifier::new(&handle));
        }
        Ok(qualifier.as_mut().unwrap().qualify_local(path_id))
    }
}
