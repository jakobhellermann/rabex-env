//! The game's scenes: built-in `levelN` files and addressables scene bundles.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use rabex::typetree::TypeTreeProvider;

use crate::Environment;
use crate::addressables::catalog::resource_providers;
use crate::handle::SerializedFileHandle;
use crate::resolver::EnvResolver;

const SCENE_INSTANCE_CLASS: &str = "UnityEngine.ResourceManagement.ResourceProviders.SceneInstance";

/// Where a scene's data lives.
#[derive(Debug, Clone)]
pub enum SceneSource {
    /// A built-in scene: the `levelN` serialized file at this build index.
    Level(usize),
    /// An addressables scene, in this bundle (relative to the build folder).
    Bundle(PathBuf),
}

impl SceneSource {
    /// Short label for listings (`level3`, `path/to/foo.bundle`).
    pub fn label(&self) -> String {
        match self {
            SceneSource::Level(index) => format!("level{index}"),
            SceneSource::Bundle(path) => format!("{}", path.display()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Scene {
    pub name: String,
    pub source: SceneSource,
}

impl<R: EnvResolver, P: TypeTreeProvider> Environment<R, P> {
    /// Built-in scenes in build order, then addressables scenes sorted by name.
    pub fn scenes(&self) -> Result<Vec<Scene>> {
        let mut scenes = Vec::new();
        let mut seen = BTreeSet::new();

        for (index, name) in self.build_settings()?.scene_names().enumerate() {
            seen.insert(name.to_owned());
            scenes.push(Scene {
                name: name.to_owned(),
                source: SceneSource::Level(index),
            });
        }

        let mut addressable = BTreeMap::new();
        if let Some(addressables) = self.addressables()? {
            let build_folder = addressables.build_folder();
            for catalog in addressables.catalogs(&self.game_files)? {
                for loc in catalog.locations() {
                    if loc.provider_id.as_str() != resource_providers::BUNDLED_ASSET
                        || loc.type_.m_ClassName.as_str() != SCENE_INSTANCE_CLASS
                    {
                        continue;
                    }
                    let Some(name) = Path::new(loc.primary_key.as_str())
                        .file_stem()
                        .and_then(|s| s.to_str())
                    else {
                        continue;
                    };
                    if seen.contains(name) || addressable.contains_key(name) {
                        continue;
                    }
                    // The scene's bundle is its ASSET_BUNDLE dependency.
                    if let Some(dep) = catalog
                        .dependencies(loc)
                        .find(|dep| dep.provider_id.as_str() == resource_providers::ASSET_BUNDLE)
                    {
                        let path = addressables.evaluate_string(&dep.internal_id);
                        let relative = Path::new(&path)
                            .strip_prefix(&build_folder)
                            .unwrap_or(Path::new(&path));
                        addressable.insert(name.to_owned(), relative.to_owned());
                    }
                }
            }
        }
        for (name, bundle) in addressable {
            scenes.push(Scene {
                name,
                source: SceneSource::Bundle(bundle),
            });
        }
        Ok(scenes)
    }

    pub fn scene(&self, name: &str) -> Result<Scene> {
        self.scenes()?
            .into_iter()
            .find(|scene| scene.name == name)
            .with_context(|| format!("no scene '{name}' in build settings or addressables catalog"))
    }

    /// The serialized file holding the scene's objects.
    pub fn load_scene(&self, scene: &Scene) -> Result<SerializedFileHandle<'_, R, P>> {
        match &scene.source {
            SceneSource::Level(index) => self.load_serialized(format!("level{index}")),
            SceneSource::Bundle(bundle) => self.load_addressables_bundle_content(bundle),
        }
    }
}
