//! Types for interacting with the [Addressables](https://docs.unity3d.com/Packages/com.unity.addressables@3.1/manual/index.html) unity package
mod archive_path;
pub mod catalog;
pub mod settings;

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use rabex::UnityVersion;
use rabex::files::bundlefile::{BundleFileReader, ExtractionConfig};
use rabex::typetree::TypeTreeProvider;
use rustc_hash::FxHashMap;

use crate::Environment;
use crate::addressables::catalog::{AddressablesCatalog, ResourceLocation, resource_providers};
use crate::addressables::settings::AddressablesSettings;
use crate::resolver::EnvResolver;

pub use archive_path::ArchivePath;

/// Data required for interacting with the collection of addressables bundles
#[non_exhaustive]
pub struct AddressablesData {
    pub settings: AddressablesSettings,
    pub cab_to_bundle: FxHashMap<String, PathBuf>,
    pub bundle_to_cab: FxHashMap<PathBuf, Vec<String>>,
}

impl std::fmt::Debug for AddressablesData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddressablesData")
            .field("settings", &self.settings)
            .field("bundle_to_cab", &self.bundle_to_cab)
            .finish()
    }
}
impl AddressablesData {
    pub fn bundle_main_archive_path(&self, bundle_path: &Path) -> Option<ArchivePath<'_>> {
        let bundle_contents = self.bundle_to_cab.get(bundle_path)?;
        let first = bundle_contents.first()?;
        let archive_path = ArchivePath::same(first);
        Some(archive_path)
    }

    pub fn build_folder(&self) -> PathBuf {
        self.settings.build_folder()
    }

    pub fn bundle_paths(&self) -> impl Iterator<Item = &Path> {
        self.bundle_to_cab.keys().map(AsRef::as_ref)
    }

    pub fn catalogs(&self, env: &impl EnvResolver) -> Result<Vec<AddressablesCatalog>> {
        self.settings
            .m_CatalogLocations
            .iter()
            .filter_map(|catalog| {
                if catalog.m_Provider
                    != "UnityEngine.AddressableAssets.ResourceProviders.ContentCatalogProvider"
                {
                    tracing::warn!("Unsupported catalog provider: '{}'", catalog.m_Provider);
                    return None;
                }
                let path = self.evaluate_string(&catalog.m_InternalId);

                Some((|| {
                    let data = env.read_path(Path::new(&path))?;
                    catalog::parse(data.as_ref())
                })())
            })
            .collect()
    }

    /// The bundle a location loads from, relative to the build folder: its own path for an
    /// `AssetBundleProvider` location, else its first `AssetBundleProvider` dependency's.
    pub fn location_bundle(
        &self,
        catalog: &AddressablesCatalog,
        loc: &ResourceLocation,
    ) -> Option<PathBuf> {
        let internal_id = if loc.provider_id.as_str() == resource_providers::ASSET_BUNDLE {
            &loc.internal_id
        } else {
            &catalog
                .dependencies(loc)
                .find(|dep| dep.provider_id.as_str() == resource_providers::ASSET_BUNDLE)?
                .internal_id
        };
        let path = self.evaluate_string(internal_id);
        let path = Path::new(&path);
        Some(
            path.strip_prefix(self.build_folder())
                .unwrap_or(path)
                .to_owned(),
        )
    }

    /// The bundle holding the asset `key` points at, and the key of its entry in the bundle's
    /// `AssetBundle.m_Container`.
    ///
    /// Only `BundledAssetProvider` locations are backed by a bundle; keys with only other
    /// providers, or with several bundled assets, are errors.
    pub fn bundled_asset(&self, env: &impl EnvResolver, key: &str) -> Result<(PathBuf, String)> {
        let mut bundled = Vec::new();
        let mut other_providers = Vec::new();
        for catalog in self.catalogs(env)? {
            for loc in catalog.locations_of_key(key).into_iter().flatten() {
                if loc.provider_id.as_str() != resource_providers::BUNDLED_ASSET {
                    other_providers.push(loc.provider_name().to_owned());
                } else if let Some(bundle) = self.location_bundle(&catalog, loc) {
                    bundled.push((bundle, self.evaluate_string(&loc.internal_id)));
                }
            }
        }

        match bundled.len() {
            0 if other_providers.is_empty() => bail!("no addressable with key '{key}'"),
            0 => bail!(
                "addressable '{key}' has no BundledAsset location (provider(s): {})",
                other_providers.join(", ")
            ),
            1 => Ok(bundled.pop().unwrap()),
            n => {
                let bundles: Vec<_> = bundled
                    .iter()
                    .map(|(bundle, _)| bundle.display().to_string())
                    .collect();
                bail!(
                    "addressable '{key}' resolves to {n} bundled assets ({})",
                    bundles.join(", ")
                )
            }
        }
    }

    pub fn evaluate_string(&self, str: &str) -> String {
        str.replace(
            "{UnityEngine.AddressableAssets.Addressables.RuntimePath}",
            "StreamingAssets/aa",
        )
    }

    #[cfg_attr(feature = "tracing-instrument", tracing::instrument(skip_all))]
    pub(crate) fn read<R: EnvResolver, P: TypeTreeProvider>(
        env: &Environment<R, P>,
    ) -> Result<Option<AddressablesData>> {
        let settings = Path::new("StreamingAssets/aa/settings.json");
        let settings_bytes = match env.game_files.read_path(settings) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let settings: AddressablesSettings = serde_json::from_slice(settings_bytes.as_ref())?;

        let aa_build = Path::new("StreamingAssets/aa").join(&settings.m_buildTarget);
        let mut lookup =
            addressables_bundle_lookup(&env.game_files, &aa_build, env.unity_version()?)
                .context("could not determine CAB locations")?;
        lookup.1.values_mut().for_each(|files| files.sort());
        let data = AddressablesData {
            settings,
            cab_to_bundle: lookup.0,
            bundle_to_cab: lookup.1,
        };
        Ok(Some(data))
    }
}

#[allow(clippy::type_complexity)]
#[cfg_attr(feature = "tracing-instrument", tracing::instrument(skip_all))]
fn addressables_bundle_lookup<R: EnvResolver>(
    env: &R,
    aa_build: &Path,
    unity_version: &UnityVersion,
) -> Result<(FxHashMap<String, PathBuf>, FxHashMap<PathBuf, Vec<String>>)> {
    use rayon::prelude::*;

    #[cfg(feature = "tracing-instrument")]
    let parent_span = tracing::Span::current();

    let files = env.list_under(aa_build)?;
    files
        .into_par_iter()
        .try_fold(
            <(FxHashMap<String, PathBuf>, FxHashMap<PathBuf, Vec<String>>)>::default,
            |mut acc, path| -> Result<_> {
                #[cfg(feature = "tracing-instrument")]
                let _parent = parent_span.enter();

                let relative = path.strip_prefix(aa_build).unwrap();

                let bundle_to_cab_files: &mut Vec<_> =
                    acc.1.entry(relative.to_owned()).or_default();

                #[cfg(feature = "tracing-instrument")]
                let _span = tracing::info_span!("read_bundle").entered();

                // Only the header is read, so mmap'ing or reading the whole
                // file would be a waste.
                let reader = env.open_path(&path)?;
                let bundle = BundleFileReader::from_reader(
                    reader,
                    &ExtractionConfig::default().with_fallback_unity_version(unity_version.clone()),
                )?;

                for file in bundle.files() {
                    acc.0.insert(file.path.clone(), relative.to_owned());
                    bundle_to_cab_files.push(file.path.clone());
                }

                Ok(acc)
            },
        )
        .try_reduce(Default::default, |mut acc, item| {
            acc.0.extend(item.0);
            acc.1.extend(item.1);
            Ok(acc)
        })
}
