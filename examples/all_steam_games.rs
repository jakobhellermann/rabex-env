use std::collections::{BTreeMap, HashSet};

use anyhow::Result;
use rabex_env::handle::SerializedFileHandle;
use rabex_env::resolver::EnvResolver;
use rabex_env::unity::types::MonoScript;
use rabex_env::utils::par_fold_reduce;

mod utils;

fn main() -> Result<()> {
    utils::for_each_steam_game(|env| {
        let name = env.app_info()?.name;
        println!("-- {name} --");

        let scripts = par_fold_reduce::<BTreeMap<String, HashSet<String>>, _>(
            env.game_files.serialized_files()?,
            |scripts, path| {
                let path = path.to_str().unwrap();
                let (file, data) = env.load_serialized_uncached(path)?;
                let file = SerializedFileHandle::new(&env, path.as_ref(), &file, data.as_ref());

                let entry = scripts.entry(path.to_owned()).or_default();
                for script in file.objects_of::<MonoScript>() {
                    let script = script.read()?;
                    entry.insert(script.full_name().into_owned());
                }
                Ok(())
            },
        )?;

        for (file, scripts) in scripts {
            if !scripts.is_empty() {
                println!("- {}: {}", file, scripts.len());
            }
        }
        Ok(())
    })
}
