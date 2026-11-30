//! End-to-end checks against a real game, which is the only way to exercise the addressables
//! catalog path of [`SceneIndex`]. Point `RABEX_JQ_GAME_DIR` at a game dir (e.g. a Silksong
//! install) to run them; without it they no-op so `cargo test` stays hermetic.
//!
//!   RABEX_JQ_GAME_DIR="$HOME/.local/share/Steam/steamapps/common/Hollow Knight Silksong" \
//!     cargo test -p rabex-jq --test game -- --nocapture

use std::path::PathBuf;

use rabex_env::Environment;
use rabex_env::addressables::ArchivePath;
use rabex_env::qualify::Qualifier;
use rabex_env::rabex::tpk::TpkTypeTreeBlob;
use rabex_env::rabex::typetree::typetree_cache::sync::TypeTreeCache;
use rabex_env::unity::types::MonoBehaviour;
use rabex_jq::jaq_json::Val;
use rabex_jq::{QueryCtx, QueryRunner, SceneIndex};

fn game_env() -> Option<Environment> {
    let dir = std::env::var_os("RABEX_JQ_GAME_DIR")?;
    let tpk = TypeTreeCache::new(TpkTypeTreeBlob::embedded());
    Some(Environment::new_in(dir, tpk).expect("RABEX_JQ_GAME_DIR is not a unity game dir"))
}

#[test]
fn scene_index_enumerates_addressable_scenes() {
    let Some(env) = game_env() else {
        eprintln!("skipping: set RABEX_JQ_GAME_DIR to run");
        return;
    };

    let index = SceneIndex::build(&env).unwrap();
    let names: Vec<_> = index.scene_names().collect();
    assert!(!names.is_empty(), "no scenes resolved");
    // Silksong ships its rooms as addressables scenes; Abyss_01 is one of them. Adjust the
    // expected name if pointing at a different game.
    assert!(
        names.contains(&"Abyss_01"),
        "expected an addressables scene 'Abyss_01' among {} resolved scenes",
        names.len(),
    );
}

/// `Judge Child (1)` in Silksong's `Coral_36` scene carries a `tk2dSpriteAnimatorDebug`,
/// which isn't in the shipped assemblies but the scene bundle embeds the type tree.
#[test]
fn embedded_script_typetree_is_read_without_the_assemblies() {
    let Some(env) = game_env() else {
        eprintln!("skipping: set RABEX_JQ_GAME_DIR to run");
        return;
    };

    let addressables = env
        .addressables()
        .unwrap()
        .expect("Silksong uses addressables");
    let (_, cabs) = addressables
        .bundle_to_cab
        .iter()
        .find(|(bundle, _)| bundle.ends_with("scenes_scenes_scenes/coral_36.bundle"))
        .expect("no Coral_36 scene bundle");
    let file = env
        .load_serialized(PathBuf::from(ArchivePath::same(&cabs[0])))
        .unwrap();

    let mut qualifier = Qualifier::new(&file);
    let behaviour = file
        .objects_of::<MonoBehaviour>()
        .find(|mb| {
            qualifier
                .qualify_local(mb.path_id())
                .is_some_and(|path| path.to_string() == "Judge Child (1)@tk2dSpriteAnimatorDebug")
        })
        .expect("no Judge Child (1) with a tk2dSpriteAnimatorDebug");

    let value = behaviour.cast::<Val>().read().unwrap();
    let ctx = QueryCtx::new(&env).unwrap();
    assert_eq!(
        QueryRunner::new("keys").unwrap().exec(&ctx, value).unwrap(),
        vec![
            rabex_jq::jaq_json::read::parse_single(
                br#"["animator", "debugPlayedAnimations", "m_Enabled", "m_GameObject", "m_Name", "m_Script"]"#
            )
            .unwrap()
        ],
    );
}
