//! Embeds every `locales/<language>/<namespace>.json`, so adding a namespace needs no code change.

use std::{env, fs, path::PathBuf};

const LANGUAGES: [&str; 4] = ["zh-Hans", "zh-Hant", "en", "ja"];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?).join("locales");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut code = String::from(
        "/// `(language code, namespace, JSON text)` for every embedded locale file.\n\
         pub static LOCALE_FILES: &[(&str, &str, &str)] = &[\n",
    );
    for language in LANGUAGES {
        let dir = root.join(language);
        println!("cargo:rerun-if-changed={}", dir.display());
        let mut files: Vec<PathBuf> = fs::read_dir(&dir)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<_, _>>()?;
        files.retain(|path| path.extension().is_some_and(|extension| extension == "json"));
        files.sort();
        for path in files {
            let Some(namespace) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            println!("cargo:rerun-if-changed={}", path.display());
            code.push_str(&format!(
                "    ({language:?}, {namespace:?}, include_str!({:?})),\n",
                path.display().to_string()
            ));
        }
    }
    code.push_str("];\n");
    fs::write(PathBuf::from(env::var("OUT_DIR")?).join("locales.rs"), code)?;
    Ok(())
}
