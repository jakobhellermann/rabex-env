//! Turning a freshly-read Unity object into a jq-friendly value.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::Result;
use jaq_json::{Rc, Val};
use rabex_env::Environment;
use rabex_env::addressables::ArchivePath;
use rabex_env::handle::SerializedFileHandle;
use rabex_env::rabex::objects::PPtr;
use rabex_env::rabex::objects::pptr::PathId;
use rabex_env::rabex::typetree::TypeTreeProvider;
use rabex_env::resolver::EnvResolver;
use rabex_env::unity::types::MonoScript;

use crate::pptr::{QualifyOptions, qualify_pptr, qualify_pptrs};
use crate::scenes::SceneIndex;

/// Extra context for [`enrich`]. Both fields are optional; leave them unset for a bare object.
#[derive(Default, Clone, Copy)]
pub struct Enrich<'a> {
    /// Tags `_self` and every pptr with the `scene` of its file.
    pub scenes: Option<&'a SceneIndex>,
    /// The object's `MonoScript`, for `_type` / `_asm`. Only meaningful for MonoBehaviours.
    pub script: Option<&'a MonoScript>,
}

/// Enrich a freshly-read object `value` (path id `path_id` in the file at `path`) in place so jq
/// queries can navigate it:
///
/// - **PPtrs** — every `{m_FileID, m_PathID}` anywhere in the object becomes a qualified pptr, the
///   shape the `deref` builtin follows (see [`qualify_pptrs`](crate::qualify_pptrs)).
/// - **`_self`** — the qualified pptr of the object itself, so it can be `deref`ed or `path`ed
///   again and carries its file, `scene` and `bundle`.
/// - **`_type`, `_asm`** — the script's full type name and assembly, when `opts.script` is set
///   (i.e. for a MonoBehaviour). Absent otherwise.
///
/// Non-object values (rare at the top level) are still PPtr-qualified but gain no `_*` keys.
pub fn enrich<R: EnvResolver, P: TypeTreeProvider>(
    value: &mut Val,
    path: &str,
    path_id: PathId,
    file: &SerializedFileHandle<'_, R, P>,
    opts: Enrich<'_>,
) -> Result<()> {
    let qualify = QualifyOptions {
        scenes: opts.scenes,
    };
    qualify_pptrs(path, file, &qualify, value)?;

    let Val::Obj(obj) = value else {
        return Ok(());
    };
    let mut map = Rc::into_inner(std::mem::take(obj)).expect("no other references to the object");

    let this = qualify_pptr(path, file, &qualify, PPtr::local(path_id))?;
    map.insert("_self".to_string().into(), this);

    if let Some(script) = opts.script {
        map.insert(
            "_type".to_string().into(),
            script.full_name().into_owned().into(),
        );
        map.insert(
            "_asm".to_string().into(),
            script.assembly_name().into_owned().into(),
        );
    }

    *value = Val::obj(map);
    Ok(())
}

/// The owning bundle's path for an addressables CAB `path`
/// or `None` if `path` isn't an addressables CAB.
pub(crate) fn bundle_label<R: EnvResolver, P: TypeTreeProvider>(
    path: &str,
    env: &Environment<R, P>,
) -> Option<String> {
    let cab = ArchivePath::try_parse(Path::new(path)).ok()??;
    let aa = env.addressables().ok()??;
    let bundle = aa.cab_to_bundle.get(cab.bundle)?;
    let mut label = bundle.display().to_string();
    if cab.bundle != cab.file {
        let _ = write!(&mut label, " ({})", cab.file);
    }
    Some(label)
}

#[cfg(test)]
mod tests {
    use super::{Enrich, enrich};
    use crate::{QualifyOptions, QueryCtx, QueryRunner, SceneIndex, qualify_pptrs};
    use jaq_json::Val;
    use rabex_env::Environment;
    use rabex_env::resolver::MemResolver;
    use rabex_env::unity::types::MonoBehaviour;
    use rabex_env_testkit::{Flat, scene_with_script_component, with_handle};

    fn val(s: &str) -> Val {
        jaq_json::read::parse_single(s.as_bytes()).unwrap()
    }

    /// Enriched values are asserted through the query engine, which is how they're actually used.
    fn query(env: &Environment<MemResolver>, q: &str, v: &Val) -> Vec<Val> {
        let ctx = QueryCtx::new(env).unwrap();
        QueryRunner::new(q).unwrap().exec(&ctx, v.clone()).unwrap()
    }

    #[test]
    fn qualifies_pptrs_and_tags_self_and_type() {
        let (bytes, go_id, mb_id) = scene_with_script_component("Hero", "HeroController");
        with_handle("level0", bytes, |file| {
            let mut go = file.object_at::<Val>(go_id).unwrap().read().unwrap();
            enrich(&mut go, "level0", go_id, file, Enrich::default()).unwrap();
            assert_eq!(
                query(file.env, "._self", &go),
                vec![val(&format!(
                    r#"{{ "file": "level0", "path_id": {go_id}, "class_id": "GameObject" }}"#
                ))],
            );
            assert_eq!(
                query(file.env, ".m_Component[0].component.class_id", &go),
                vec![val(r#""Transform""#)],
            );
            assert_eq!(query(file.env, "._type", &go), vec![val("null")]);

            let script = file
                .object_at::<MonoBehaviour>(mb_id)
                .unwrap()
                .mono_script()
                .unwrap();
            let mut mb = file.object_at::<Val>(mb_id).unwrap().read().unwrap();
            let opts = Enrich {
                scenes: None,
                script: script.as_ref(),
            };
            enrich(&mut mb, "level0", mb_id, file, opts).unwrap();
            assert_eq!(
                query(file.env, "[._type, ._asm]", &mb),
                vec![val(r#"["HeroController", "Assembly-CSharp.dll"]"#)]
            );
        });
    }

    #[test]
    fn self_and_pptrs_carry_the_scene_of_their_file() {
        let (bytes, go_id, _) = scene_with_script_component("Hero", "HeroController");
        with_handle("level0", bytes, |file| {
            let scenes = SceneIndex::from_levels(&["Boot"]);
            let mut go = file.object_at::<Val>(go_id).unwrap().read().unwrap();
            let opts = Enrich {
                scenes: Some(&scenes),
                script: None,
            };
            enrich(&mut go, "level0", go_id, file, opts).unwrap();
            assert_eq!(
                query(file.env, "[._self, .m_Component[0].component]", &go),
                vec![val(&format!(
                    r#"[{{ "file": "level0", "path_id": {go_id}, "class_id": "GameObject", "scene": "Boot" }},
                        {{ "file": "level0", "path_id": {}, "class_id": "Transform", "scene": "Boot" }}]"#,
                    go_id + 1
                ))],
            );
        });
    }

    #[test]
    fn script_name_of_an_object_and_of_pptrs() {
        let (bytes, _, mb_id) = scene_with_script_component("Hero", "HeroController");
        with_handle("level0", bytes, |file| {
            let mut mb = file.object_at::<Val>(mb_id).unwrap().read().unwrap();
            enrich(&mut mb, "level0", mb_id, file, Enrich::default()).unwrap();
            // The behaviour itself, a pptr to it, and a pptr to a Transform, which has no script.
            assert_eq!(
                query(
                    file.env,
                    "[script_name, (._self | script_name), (.m_GameObject | deref | .m_Component[0].component | script_name)]",
                    &mb
                ),
                vec![val(r#"["HeroController", "HeroController", null]"#)],
            );
        });
    }

    #[test]
    fn path_disambiguates_siblings_and_addresses_components() {
        let (bytes, go_ids) = Flat::new(&["Root", "Root", "Other"]).write();
        with_handle("level0", bytes, |file| {
            let paths: Vec<Val> = go_ids
                .iter()
                .flat_map(|&id| {
                    let mut go = file.object_at::<Val>(id).unwrap().read().unwrap();
                    enrich(&mut go, "level0", id, file, Enrich::default()).unwrap();
                    query(file.env, "[path, (.m_Component[0].component | path)]", &go)
                })
                .collect();
            assert_eq!(
                paths,
                vec![
                    val(r#"["Root:0", "Root:0@Transform"]"#),
                    val(r#"["Root:1", "Root:1@Transform"]"#),
                    val(r#"["Other", "Other@Transform"]"#),
                ],
            );
        });
    }

    #[test]
    fn path_of_a_script_behaviour_and_a_loose_asset() {
        let (bytes, _, mb_id) = scene_with_script_component("Hero", "HeroController");
        with_handle("level0", bytes, |file| {
            let mut mb = file.object_at::<Val>(mb_id).unwrap().read().unwrap();
            enrich(&mut mb, "level0", mb_id, file, Enrich::default()).unwrap();
            // The behaviour's own path, and its MonoScript, which has no GameObject.
            assert_eq!(
                query(file.env, "[path, (.m_Script | path)]", &mb),
                vec![val(r#"["Hero@HeroController", null]"#)],
            );
        });
    }

    #[test]
    fn dangling_ref_qualifies_without_class_id_and_does_not_fail() {
        let (bytes, _) = Flat::new(&["Root"]).write();
        with_handle("level0", bytes, |file| {
            // A local pptr to a path id that doesn't exist.
            let mut v = val(r#"{ "ref": { "m_FileID": 0, "m_PathID": 999999 } }"#);
            qualify_pptrs("level0", file, &QualifyOptions::default(), &mut v).unwrap();
            assert_eq!(
                query(file.env, ".ref", &v),
                vec![val(r#"{ "file": "level0", "path_id": 999999 }"#)]
            );
        });
    }
}
