//! Build tooling, run as `cargo xtask <command>`.
//!
//! Building for the browser takes several steps that plain `cargo build`
//! cannot express: the mods and the browser crates are compiled for
//! `wasm32-unknown-unknown`, the browser crates are post-processed by
//! `wasm-bindgen`, and everything is gathered under `web/`.

use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

const TARGET: &str = "wasm32-unknown-unknown";
/// Must equal the `wasm-bindgen` version pinned in the workspace manifest.
const WASM_BINDGEN_VERSION: &str = "0.2.130";
const USAGE: &str = "\
usage: cargo xtask <command>

commands:
  build [--dev]             build the engine and the mods into web/
  serve [--dev] [--port N]  build, then serve web/ on http://localhost:N (default 8080)

Builds are optimised unless --dev is given.";

type Result<T = ()> = std::result::Result<T, String>;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let release = !args.iter().any(|arg| arg == "--dev");
    let result = match args.first().map(String::as_str) {
        Some("build") => build(release),
        Some("serve") => {
            let port = args.iter().position(|arg| arg == "--port").and_then(|i| args.get(i + 1));
            match port.map_or(Ok(8080), |port| port.parse::<u16>()) {
                Ok(port) => build(release).and_then(|()| serve(port)),
                Err(_) => Err("--port needs a number".into()),
            }
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask lives in the workspace root").to_path_buf()
}

fn run(command: &mut Command) -> Result {
    let shown = format!("{command:?}");
    match command.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("{shown} failed ({status})")),
        Err(error) => Err(format!("could not run {shown}: {error}")),
    }
}

fn cargo_build(packages: &[String], release: bool) -> Result {
    let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command.current_dir(root()).args(["build", "--target", TARGET]);
    if release {
        command.arg("--release");
    }
    for package in packages {
        command.args(["-p", package]);
    }
    run(&mut command).map_err(|error| format!("{error}\nhint: is the target installed? rustup target add {TARGET}"))
}

fn build(release: bool) -> Result {
    let root = root();
    let web = root.join("web");
    check_wasm_bindgen()?;

    // Mods: every crate under mods/ becomes web/mods/<name>.wasm. They are
    // always optimised; they are small and it keeps them fast to download.
    let mods = mod_packages(&root)?;
    cargo_build(&mods, true)?;
    let mods_out = web.join("mods");
    fs::create_dir_all(&mods_out).map_err(|e| e.to_string())?;
    let mut manifest = Vec::new();
    for name in &mods {
        let file = format!("{}.wasm", name.replace('-', "_"));
        let built = root.join("target").join(TARGET).join("release").join(&file);
        fs::copy(&built, mods_out.join(&file)).map_err(|e| format!("copying {}: {e}", built.display()))?;
        manifest.push(format!("\"{file}\""));
    }
    fs::write(mods_out.join("mods.json"), format!("[{}]\n", manifest.join(", "))).map_err(|e| e.to_string())?;

    // The engine: one wasm module per kind of isolate.
    cargo_build(&["rve-client-web".into(), "rve-sim-web".into(), "rve-jobs-web".into()], release)?;
    let profile = if release { "release" } else { "debug" };
    for (module, out) in [("rve_client_web", "client"), ("rve_sim_web", "sim"), ("rve_jobs_web", "jobs")] {
        let wasm = root.join("target").join(TARGET).join(profile).join(format!("{module}.wasm"));
        run(Command::new("wasm-bindgen")
            .args(["--target", "web", "--no-typescript", "--out-dir"])
            .arg(web.join("pkg").join(out))
            .arg(wasm))?;
    }
    println!("built {} mod(s) and the engine into {}", mods.len(), web.display());
    Ok(())
}

fn check_wasm_bindgen() -> Result {
    let install = format!("cargo install wasm-bindgen-cli --version {WASM_BINDGEN_VERSION} --locked");
    let output = Command::new("wasm-bindgen")
        .arg("--version")
        .output()
        .map_err(|_| format!("wasm-bindgen is not installed; run: {install}"))?;
    let version = String::from_utf8_lossy(&output.stdout);
    if version.split_whitespace().nth(1) != Some(WASM_BINDGEN_VERSION) {
        return Err(format!("found `{}` but need {WASM_BINDGEN_VERSION}; run: {install}", version.trim()));
    }
    Ok(())
}

/// Names of the packages under `mods/`.
fn mod_packages(root: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(root.join("mods")).map_err(|e| format!("reading mods/: {e}"))? {
        let manifest = entry.map_err(|e| e.to_string())?.path().join("Cargo.toml");
        let Ok(text) = fs::read_to_string(&manifest) else { continue };
        let name = text
            .lines()
            .find_map(|line| {
                line.strip_prefix("name").map(|rest| rest.trim_start_matches([' ', '=']).trim_matches('"'))
            })
            .ok_or_else(|| format!("{} has no package name", manifest.display()))?;
        names.push(name.to_string());
    }
    names.sort();
    Ok(names)
}

/// A static file server, enough for development. It sends `no-store` so a
/// rebuild is picked up by a plain reload.
fn serve(port: u16) -> Result {
    let web = root().join("web");
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("cannot listen on port {port}: {e}"))?;
    println!("serving {} at http://localhost:{port}  (Ctrl-C to stop)", web.display());
    for stream in listener.incoming().flatten() {
        let web = web.clone();
        std::thread::spawn(move || {
            let _ = respond(stream, &web);
        });
    }
    Ok(())
}

fn respond(mut stream: TcpStream, web: &Path) -> std::io::Result<()> {
    let mut request = String::new();
    BufReader::new(&stream).read_line(&mut request)?;
    let mut parts = request.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/"));
    let path = target.split(['?', '#']).next().unwrap_or("/").trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };

    let allowed = (method == "GET" || method == "HEAD") && !path.split('/').any(|part| part == ".." || part.is_empty());
    let body = if allowed { fs::read(web.join(path)).ok() } else { None };
    let (status, kind, body) = match body {
        Some(body) => ("200 OK", content_type(path), body),
        None => ("404 Not Found", "text/plain; charset=utf-8", b"not found\n".to_vec()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    if method != "HEAD" {
        stream.write_all(&body)?;
    }
    stream.flush()
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    }
}
