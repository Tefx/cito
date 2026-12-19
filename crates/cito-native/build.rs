use std::{env, fs, path::Path, process::Command};

fn run(program: &str, args: &[&str]) {
    let status = Command::new(program)
        .args(args)
        .status()
        .unwrap_or_else(|e| {
            panic!("Cannot run {program}: {e}");
        });
    assert!(status.success(), "{program} failed: {status}");
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("TARGET").as_deref() != Ok("aarch64-apple-darwin") {
        return;
    }
    let manifest = env::var("CARGO_MANIFEST_DIR").unwrap();
    let root = Path::new(&manifest).join("../..");
    let source_dir = root.join("src/macos");
    let release = env::var("PROFILE").as_deref() == Ok("release");
    let mut sources: Vec<_> = fs::read_dir(&source_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "swift"))
        .filter(|path| {
            !release
                || path
                    .file_name()
                    .is_none_or(|name| name != "HeadlessOracle.swift")
        })
        .collect();
    sources.sort();
    println!("cargo:rerun-if-changed={}", source_dir.display());
    for source in &sources {
        println!("cargo:rerun-if-changed={}", source.display());
    }
    // Keep test diagnostics out of the staged companion and publish the test
    // runner's private path even when its binary is already up to date.
    let output = if release {
        root.join("bin/cito-ui-darwin-arm64")
    } else {
        let private = Path::new(&env::var_os("OUT_DIR").unwrap()).join("cito-ui");
        println!("cargo:rustc-env=CITO_TEST_BUILT_UI={}", private.display());
        let modified = |path: &Path| fs::metadata(path).ok().and_then(|m| m.modified().ok());
        if private.is_file()
            && modified(&private).is_some_and(|built| {
                sources
                    .iter()
                    .chain([&source_dir, &Path::new(&manifest).join("build.rs")])
                    .all(|input| modified(input).is_some_and(|changed| changed <= built))
            })
        {
            return;
        }
        private
    };
    let temporary = output.with_extension(format!("{}.tmp", std::process::id()));
    let mut args = vec![
        if release { "-O" } else { "-Onone" },
        "-warnings-as-errors",
        "-target",
        "arm64-apple-macos13.0",
    ];
    if !release {
        args.push("-DCITO_HEADLESS_ORACLE");
    }
    args.extend(sources.iter().map(|source| source.to_str().unwrap()));
    args.extend(["-o", temporary.to_str().unwrap()]);
    run("/usr/bin/swiftc", &args);
    run("/usr/bin/strip", &["-x", temporary.to_str().unwrap()]);
    run(
        "/usr/bin/codesign",
        &["--force", "--sign", "-", temporary.to_str().unwrap()],
    );
    fs::rename(&temporary, &output).unwrap();
}
