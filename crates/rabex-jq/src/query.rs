//! The jq engine: compiling a query and running it over enriched object values, with a native
//! `deref` filter that follows a qualified PPtr through the [`Environment`].

use anyhow::{Context as _, Result, anyhow};
use core::marker::PhantomData;
use jaq_core::{Cv, DataT, Filter, Lut, ValXs, Vars, data, load, unwrap_valr};
use jaq_json::Val;
use jaq_std::input::{self, Inputs};
use rabex_env::Environment;
use rabex_env::handle::SerializedFileHandle;
use rabex_env::rabex::objects::PPtr;
use rabex_env::rabex::objects::pptr::PathId;
use rabex_env::rabex::tpk::TpkTypeTreeBlob;
use rabex_env::rabex::typetree::TypeTreeProvider;
use rabex_env::rabex::typetree::typetree_cache::sync::TypeTreeCache;
use rabex_env::resolver::{EnvResolver, GameFiles};
use rabex_env::unity::types::MonoScript;

use crate::enrich::{Enrich, enrich};
use crate::paths::{PathIndex, PathLookup};
use crate::pptr::{QualifiedPPtr, field};
use crate::scenes::SceneIndex;

/// What queries resolve against: the [`Environment`] plus the indexes the builtins share across
/// objects (scenes for tagging, a per-file hierarchy cache for `path`). Build one per env and reuse
/// it across [`QueryRunner::exec`] calls.
pub struct QueryCtx<'env, R = GameFiles, P = TypeTreeCache<TpkTypeTreeBlob>> {
    pub env: &'env Environment<R, P>,
    pub scenes: SceneIndex,
    paths: PathIndex<'env, R, P>,
}

impl<'env, R: EnvResolver, P: TypeTreeProvider> QueryCtx<'env, R, P> {
    pub fn new(env: &'env Environment<R, P>) -> Result<Self> {
        Ok(QueryCtx {
            env,
            scenes: SceneIndex::build(env)?,
            paths: PathIndex::new(env),
        })
    }

    /// A context that tags no scenes, skipping the addressables catalog parse [`Self::new`] does.
    pub fn without_scenes(env: &'env Environment<R, P>) -> Self {
        QueryCtx {
            env,
            scenes: SceneIndex::default(),
            paths: PathIndex::new(env),
        }
    }

    /// [`enrich`] `value` (path id `path_id` in the file at `path`), tagging scenes from this context.
    pub fn enrich(
        &self,
        value: &mut Val,
        path: &str,
        path_id: PathId,
        file: &SerializedFileHandle<'_, R, P>,
        script: Option<&MonoScript>,
    ) -> Result<()> {
        let opts = Enrich {
            scenes: Some(&self.scenes),
            script,
        };
        enrich(value, path, path_id, file, opts)
    }
}

fn deref<R: EnvResolver, P: TypeTreeProvider>(
    env: &Environment<R, P>,
    scenes: &SceneIndex,
    pptr: Val,
) -> Result<Val> {
    if pptr == Val::Null {
        return Ok(Val::Null);
    }
    let qualified = QualifiedPPtr::from_val(&pptr)?;

    let file = env
        .load_serialized(&qualified.file)
        .with_context(|| format!("Failed to load '{}'", qualified.file))?;
    let target = file.deref(PPtr::local(qualified.path_id).typed::<Val>())?;
    let mut value = target.read().map_err(|e| {
        anyhow!(
            "Failed to read object {} in {}: {e}",
            qualified.path_id,
            qualified.file
        )
    })?;

    let script = target.mono_script()?;
    enrich(
        &mut value,
        &qualified.file,
        qualified.path_id,
        &file,
        Enrich {
            scenes: Some(scenes),
            script: script.as_ref(),
        },
    )?;
    Ok(value)
}

// Pulling the body into a generic fn with a *named* `'a` (rather than inlining in the closure) is
// what makes `ctx.data()` unambiguous — exactly how jaq-std's `inputs` reaches its data.
fn deref_native<'a, R, P>(cv: Cv<'a, DataKind<R, P>>) -> ValXs<'a, Val>
where
    R: EnvResolver + 'static,
    P: TypeTreeProvider + 'static,
{
    let (ctx, val) = cv;
    let data = ctx.data();
    let obj = deref(data.env, data.scenes, val).map_err(|e| {
        jaq_core::Exn::from(jaq_core::Error::str(format!("Cannot call `deref`: {e}")))
    });
    Box::new(core::iter::once(obj))
}

/// The qualified pptr `v` stands for: an enriched object's `_self`, or `v` itself.
fn target_pptr(v: &Val) -> Result<QualifiedPPtr> {
    let this = match v {
        Val::Obj(map) => field(map, "_self"),
        _ => None,
    };
    QualifiedPPtr::from_val(this.unwrap_or(v))
}

/// The script class name of a MonoBehaviour, given a qualified PPtr to it or an enriched object,
/// read without deserializing the behaviour. `null` if it has none.
fn script_name<R: EnvResolver, P: TypeTreeProvider>(
    env: &Environment<R, P>,
    v: Val,
) -> Result<Val> {
    if v == Val::Null {
        return Ok(Val::Null);
    }
    let target = target_pptr(&v)?;
    let file = env.load_serialized(&target.file)?;
    let script = file
        .deref(PPtr::local(target.path_id).typed::<()>())?
        .mono_script()?;
    Ok(script.map_or(Val::Null, |s| s.m_ClassName.into()))
}

fn script_name_native<'a, R, P>(cv: Cv<'a, DataKind<R, P>>) -> ValXs<'a, Val>
where
    R: EnvResolver + 'static,
    P: TypeTreeProvider + 'static,
{
    let (ctx, val) = cv;
    let name = script_name(ctx.data().env, val).map_err(|e| {
        jaq_core::Exn::from(jaq_core::Error::str(format!(
            "Cannot call `script_name`: {e}"
        )))
    });
    Box::new(core::iter::once(name))
}

/// The hierarchy [`ComponentPath`](rabex_env::component_path::ComponentPath) of an object, given a
/// qualified PPtr to it or an enriched object (via its `_self`). `null` for a loose asset.
fn path(paths: &dyn PathLookup, v: Val) -> Result<Val> {
    if v == Val::Null {
        return Ok(Val::Null);
    }
    let target = target_pptr(&v)?;
    let path = paths.path(&target.file, target.path_id)?;
    Ok(path.map_or(Val::Null, |p| p.to_string().into()))
}

fn path_native<'a, R, P>(cv: Cv<'a, DataKind<R, P>>) -> ValXs<'a, Val>
where
    R: EnvResolver + 'static,
    P: TypeTreeProvider + 'static,
{
    let (ctx, val) = cv;
    let path = path(ctx.data().paths, val)
        .map_err(|e| jaq_core::Exn::from(jaq_core::Error::str(format!("Cannot call `path`: {e}"))));
    Box::new(core::iter::once(path))
}

fn funs<R, P>() -> impl Iterator<Item = jaq_core::native::Fun<DataKind<R, P>>>
where
    R: EnvResolver + 'static,
    P: TypeTreeProvider + 'static,
{
    [
        (
            "deref",
            vec![].into_boxed_slice(),
            jaq_core::Native::new(|cv| deref_native::<R, P>(cv)),
        ),
        (
            "script_name",
            vec![].into_boxed_slice(),
            jaq_core::Native::new(|cv| script_name_native::<R, P>(cv)),
        ),
        (
            "path",
            vec![].into_boxed_slice(),
            jaq_core::Native::new(|cv| path_native::<R, P>(cv)),
        ),
    ]
    .into_iter()
}

/// A compiled jq query, ready to run over object values via [`QueryRunner::exec`]. Generic over the
/// resolver/provider with defaults matching [`Environment`], so callers name neither in practice.
pub struct QueryRunner<R = GameFiles, P = TypeTreeCache<TpkTypeTreeBlob>>
where
    R: 'static,
    P: 'static,
{
    filter: Filter<DataKind<R, P>>,
}

impl<R: EnvResolver + 'static, P: TypeTreeProvider + 'static> QueryRunner<R, P> {
    pub fn set_query(&mut self, query: &str) -> Result<()> {
        *self = QueryRunner::new(query)?;
        Ok(())
    }

    pub fn new(query: &str) -> Result<Self> {
        let jq_defs = load::parse(include_str!("defs.jq"), |p| p.defs()).unwrap();

        let loader = load::Loader::new(
            jaq_core::defs()
                .chain(jaq_std::defs())
                .chain(jaq_json::defs())
                .chain(jq_defs),
        );

        let program = load::File {
            code: query,
            path: (),
        };
        let arena = load::Arena::default();
        let modules = loader.load(&arena, program).map_err(load_errors)?;

        let filter = jaq_core::Compiler::default()
            .with_funs(
                jaq_core::funs()
                    .chain(jaq_std::funs())
                    .chain(jaq_json::funs())
                    .chain(funs::<R, P>()),
            )
            .compile(modules)
            .map_err(|errors| {
                let mut text = String::new();
                for (_, all) in errors {
                    for (found, undefined) in all {
                        text.push_str(&format!("undefined {}: {}\n", undefined.as_str(), found));
                    }
                }
                text.truncate(text.len().saturating_sub(1));
                anyhow!("{text}")
            })?;

        Ok(QueryRunner { filter })
    }

    /// Run the query over one object `item`, resolving the builtins against `ctx`. Returns every
    /// value the query yields for that input.
    pub fn exec(&self, ctx: &QueryCtx<'_, R, P>, item: Val) -> Result<Vec<Val>> {
        let inputs = jaq_std::input::RcIter::new(core::iter::empty());
        let data = Data {
            lut: &self.filter.lut,
            inputs: &inputs,
            env: ctx.env,
            scenes: &ctx.scenes,
            paths: &ctx.paths,
        };
        let out = self.filter.id.run::<DataKind<R, P>>((
            jaq_core::Ctx::new(&data, Vars::new(core::iter::empty())),
            item,
        ));
        unwrap_valr(out.collect::<Result<Vec<_>, _>>()).map_err(|e| anyhow!("{e}"))
    }
}

fn load_errors(errors: Vec<(load::File<&str, ()>, load::Error<&str>)>) -> anyhow::Error {
    let mut text = String::new();
    for (_, error) in errors {
        match error {
            load::Error::Io(items) => {
                for (path, error) in items {
                    text.push_str(&format!("could not load file {path}: {error}\n"));
                }
            }
            load::Error::Lex(items) => {
                for (expected, found) in items {
                    text.push_str(&format!("expected {}, found {found}\n", expected.as_str()));
                }
            }
            load::Error::Parse(items) => {
                for (expected, found) in items {
                    let found = if found.is_empty() {
                        "unexpected end of input"
                    } else {
                        found
                    };
                    text.push_str(&format!("expected {}, found {found}\n", expected.as_str()));
                }
            }
        }
    }
    text.truncate(text.len().saturating_sub(1));
    anyhow!("{text}")
}

// `DataT` must be `'static`, so the resolver/provider ride along as `PhantomData` type params
// rather than borrowed values; the actual `&Environment<R, P>` lives in `Data`, threaded in per
// `exec` call. Defaults mirror `Environment`'s, so callers name neither.
pub struct DataKind<R = GameFiles, P = TypeTreeCache<TpkTypeTreeBlob>>(PhantomData<fn() -> (R, P)>);

impl<R: 'static, P: 'static> DataT for DataKind<R, P> {
    type V<'a> = Val;
    type Data<'a> = &'a Data<'a, R, P>;
}

pub struct Data<'a, R = GameFiles, P = TypeTreeCache<TpkTypeTreeBlob>>
where
    R: 'static,
    P: 'static,
{
    lut: &'a Lut<DataKind<R, P>>,
    inputs: Inputs<'a, Val>,
    env: &'a Environment<R, P>,
    scenes: &'a SceneIndex,
    paths: &'a (dyn PathLookup + 'a),
}

impl<'a, R: 'static, P: 'static> data::HasLut<'a, DataKind<R, P>> for &'a Data<'a, R, P> {
    fn lut(&self) -> &'a Lut<DataKind<R, P>> {
        self.lut
    }
}

impl<'a, R: 'static, P: 'static> input::HasInputs<'a, Val> for &'a Data<'a, R, P> {
    fn inputs(&self) -> Inputs<'a, Val> {
        self.inputs
    }
}

#[cfg(test)]
mod tests {
    use super::{QueryCtx, QueryRunner};
    use jaq_json::Val;
    use rabex_env::Environment;
    use rabex_env::resolver::MemResolver;

    fn val(s: &str) -> Val {
        jaq_json::read::parse_single(s.as_bytes()).unwrap()
    }

    fn tpk() -> rabex_env::rabex::typetree::typetree_cache::sync::TypeTreeCache<
        rabex_env::rabex::tpk::TpkTypeTreeBlob,
    > {
        rabex_env::rabex::typetree::typetree_cache::sync::TypeTreeCache::new(
            rabex_env::rabex::tpk::TpkTypeTreeBlob::embedded(),
        )
    }

    /// Env-free queries: an empty in-memory env is enough because they never resolve a PPtr.
    fn run(query: &str, input: &str) -> Vec<Val> {
        let env = Environment::new(MemResolver::new(), tpk());
        let runner = QueryRunner::new(query).unwrap();
        runner
            .exec(&QueryCtx::new(&env).unwrap(), val(input))
            .unwrap()
    }

    #[test]
    fn plain_field_access() {
        assert_eq!(run(".a", r#"{"a": 1, "b": 2}"#), vec![val("1")]);
    }

    #[test]
    fn builtin_defs_available() {
        // `name` comes from defs.jq.
        assert_eq!(run("name", r#"{"m_Name": "Hero"}"#), vec![val(r#""Hero""#)]);
        assert_eq!(
            run(".[] | nonnull", "[1, null, 2]"),
            vec![val("1"), val("2")]
        );
    }

    #[test]
    fn round_to_digits() {
        assert_eq!(
            run("map(round(2))", "[0.30000001192092896, 1.005, -2.499, 3]"),
            vec![val("[0.3, 1.0, -2.5, 3.0]")]
        );
    }

    #[test]
    fn box2d_applies_offset_and_scale() {
        let t = r#"{pos: {x: 10, y: 5, z: 0}, rot: {x: 0, y: 0, z: 0, w: 1}, scale: {x: 2, y: -3, z: 1}}"#;
        assert_eq!(
            run(
                &format!("box2d({t})"),
                r#"{"m_Offset": {"x": 1, "y": 2}, "m_Size": {"x": 4, "y": 1}}"#
            ),
            vec![val(
                r#"{"center": {"x": 12, "y": -1}, "size": {"x": 8, "y": 3}}"#
            )]
        );
    }

    #[test]
    fn euler_angles_inverts_unity_rotation_order() {
        // Unity composes eulerAngles (x, y, z) as qy * qx * qz
        let q = |axis: &str, deg: f64| {
            let (s, c) = (deg.to_radians() / 2.0).sin_cos();
            let [x, y, z] = ["x", "y", "z"].map(|a| if a == axis { s } else { 0.0 });
            format!("{{x: {x}, y: {y}, z: {z}, w: {c}}}")
        };
        let rot = format!(
            "qmul(qmul({}; {}); {})",
            q("y", 20.0),
            q("x", -10.0),
            q("z", 30.0)
        );
        assert_eq!(
            run(
                &format!("{rot} | euler_angles | map_values(round(6))"),
                "null"
            ),
            vec![val(r#"{"x": 350.0, "y": 20.0, "z": 30.0}"#)]
        );
    }

    #[test]
    fn builtins_pass_null_through() {
        assert_eq!(run("deref", "null"), vec![val("null")]);
        assert_eq!(run("script_name", "null"), vec![val("null")]);
        assert_eq!(run("path", "null"), vec![val("null")]);
    }

    #[test]
    fn invalid_query_is_a_compile_error() {
        let result: anyhow::Result<QueryRunner> = QueryRunner::new(".[");
        assert!(result.is_err());
    }

    /// `deref` resolves a qualified PPtr through the env passed to `exec`. The `GameFiles` resolver
    /// wants a real dir, so the fixture is staged as `<tmp>/Game_Data/level0`.
    #[test]
    fn deref_follows_a_qualified_pptr() {
        use rabex_env::resolver::GameFiles;
        use rabex_env_testkit::Flat;

        let (bytes, go_ids) = Flat::new(&["Player"]).write();
        let tmp = tempfile::TempDir::new().unwrap();
        let data_dir = tmp.path().join("Game_Data");
        std::fs::create_dir(&data_dir).unwrap();
        std::fs::write(data_dir.join("level0"), bytes).unwrap();

        let env = Environment::new(GameFiles::probe(tmp.path()).unwrap(), tpk());
        let runner = QueryRunner::new("deref | .m_Name").unwrap();
        let pptr = val(&format!(
            r#"{{ "file": "level0", "path_id": {} }}"#,
            go_ids[0]
        ));
        let ctx = QueryCtx::new(&env).unwrap();
        assert_eq!(runner.exec(&ctx, pptr).unwrap(), vec![val(r#""Player""#)]);
    }
}
