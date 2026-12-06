use std::{
    env, fs,
    io::{self, Write},
    path::Path,
};

fn main() -> io::Result<()> {
    let base = env::var_os("CARGO_MANIFEST_DIR").unwrap();
    let dist = Path::new(&base).join("../../../web/dist");
    println!("cargo:rerun-if-changed={}", dist.display());
    println!("cargo:rerun-if-env-changed=FORGED_REQUIRE_WEB_ASSETS");
    let index = dist.join("index.html");
    let mut assets = Vec::new();
    if index.is_file() {
        collect(&dist, &mut assets)?;
    }
    let require_web = env::var_os("FORGED_REQUIRE_WEB_ASSETS").as_deref() == Some("1".as_ref());
    let asset_dir = dist.join("assets");
    if require_web
        && (!assets.contains(&index)
            || fs::metadata(&index)?.len() == 0
            || !assets.iter().any(|asset| {
                asset.starts_with(&asset_dir)
                    && asset.extension().is_some_and(|extension| extension == "js")
                    && fs::metadata(asset).is_ok_and(|meta| meta.len() > 0)
            }))
    {
        return Err(io::Error::other(
            "missing React bundle; build web/dist before compiling Forge",
        ));
    }
    if require_web
        && [
            "api-docs/init.js",
            "api-docs/swagger-ui-bundle.js",
            "api-docs/swagger-ui.css",
        ]
        .iter()
        .any(|name| {
            let path = dist.join(name);
            !assets.contains(&path) || fs::metadata(path).is_ok_and(|meta| meta.len() == 0)
        })
    {
        return Err(io::Error::other(
            "missing Swagger UI assets; rebuild web/dist before compiling Forge",
        ));
    }
    let out = env::var_os("OUT_DIR").unwrap();
    let mut output = fs::File::create(Path::new(&out).join("web_assets.rs"))?;
    writeln!(output, "&[")?;
    assets.sort_unstable_by(|left, right| left.as_os_str().cmp(right.as_os_str()));
    for asset in assets {
        let name = asset.strip_prefix(&dist).map_err(io::Error::other)?;
        let name = name
            .to_str()
            .ok_or_else(|| io::Error::other("invalid asset filename"))?;
        let path = asset
            .to_str()
            .ok_or_else(|| io::Error::other("invalid asset path"))?;
        writeln!(output, "({name:?}, include_bytes!({path:?})),")?;
    }
    writeln!(output, "]")
}

fn collect(directory: &Path, assets: &mut Vec<std::path::PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect(&entry.path(), assets)?;
        } else if kind.is_file() {
            assets.push(entry.path());
        }
    }
    Ok(())
}
