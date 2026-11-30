//! `share` CLI — the one-click share flow from a terminal.
//!
//! Usage (run from the workspace root):
//! ```sh
//! cargo run -p share -- status
//! cargo run -p share -- export
//! cargo run -p share -- zip
//! cargo run -p share -- serve
//! cargo run -p share -- publish --dry-run
//! cargo run -p share -- publish
//! ```
//!
//! `publish` (non-dry-run) is the real thing: it reads the API key
//! from `~/.config/stanbeyond-spark/itch.key` and runs
//! `butler push`. It refuses with the exact missing-key /
//! missing-butler message when either is absent. The key is never
//! printed.

use share::{
    butler_available, butler_missing_message, create_zip, export_html, itch_project_url,
    key_present, publish, publish_dry_run, read_api_key, ButlerUploader, LocalServer, ShareConfig,
    ShareError, LOADER_PAGE,
};
use std::path::PathBuf;

fn usage() -> ! {
    eprintln!(
        "usage: share <status|export|zip|serve|publish> [--dry-run] [--project <name>] [--itch-user <user>] [--itch-project <slug>]\n\
         \n\
         status   — key present? butler present? (never prints the key)\n\
         export   — run packaging/html-wasm.sh and verify the bundle\n\
         zip      — export (if needed) and zip the bundle\n\
         serve    — serve the exported folder on localhost, print the play link\n\
         publish  — export + zip + `butler push` to itch.io (needs key + butler)\n\
         \n\
         The itch.io API key goes in ~/.config/stanbeyond-spark/itch.key\n\
         (get one at https://itch.io/user/settings/api-keys)."
    );
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    if !matches!(cmd, "status" | "export" | "zip" | "serve" | "publish") {
        usage();
    }
    let mut project = "my-game".to_string();
    let mut itch_user: Option<String> = None;
    let mut itch_project: Option<String> = None;
    let mut dry_run = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--dry-run" => dry_run = true,
            "--project" => {
                project = args.get(i + 1).cloned().unwrap_or_else(|| usage());
                i += 1;
            }
            "--itch-user" => {
                itch_user = Some(args.get(i + 1).cloned().unwrap_or_else(|| usage()));
                i += 1;
            }
            "--itch-project" => {
                itch_project = Some(args.get(i + 1).cloned().unwrap_or_else(|| usage()));
                i += 1;
            }
            other => {
                eprintln!("unknown argument: {other}");
                usage();
            }
        }
        i += 1;
    }
    // The workspace root is the repo root (two levels up from this
    // crate); allow STANBEYOND_WORKSPACE to override it.
    let workspace_root = std::env::var("STANBEYOND_WORKSPACE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
        });
    // Normalize (drop the `../..`) so printed paths are clean.
    let workspace_root = std::fs::canonicalize(&workspace_root).unwrap_or(workspace_root);
    let mut config = ShareConfig::new(workspace_root, project);
    config.itch_user = itch_user;
    config.itch_project = itch_project;

    let code = match cmd {
        "status" => cmd_status(&config),
        "export" => cmd_export(&config),
        "zip" => cmd_zip(&config),
        "serve" => cmd_serve(&config),
        "publish" => cmd_publish(&config, dry_run),
        _ => unreachable!(),
    };
    std::process::exit(code);
}

fn cmd_status(config: &ShareConfig) -> i32 {
    println!("key slot: {}", config.key_path().display());
    println!(
        "itch.io API key: {}",
        if key_present(config) {
            "present"
        } else {
            "MISSING"
        }
    );
    println!(
        "butler: {}",
        if butler_available(&config.butler_program()) {
            "installed"
        } else {
            "MISSING"
        }
    );
    match config.itch_target() {
        Ok(t) => println!("itch target: {t}:html"),
        Err(_) => println!("itch target: (no user set — pass --itch-user)"),
    }
    if !key_present(config) {
        println!("\n{}", read_api_key(config).unwrap_err());
        return 1;
    }
    if !butler_available(&config.butler_program()) {
        println!("\n{}", butler_missing_message());
        return 1;
    }
    0
}

fn cmd_export(config: &ShareConfig) -> i32 {
    match export_html(config) {
        Ok(outcome) => {
            println!("exported: {}", outcome.bundle.dir.display());
            println!(
                "  loader: {} ({} bytes)",
                outcome.bundle.html_path.display(),
                outcome.bundle.html_bytes
            );
            println!(
                "  wasm:   {} ({} bytes)",
                outcome.bundle.wasm_path.display(),
                outcome.bundle.wasm_bytes
            );
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn zip_path_for(config: &ShareConfig) -> Result<PathBuf, ShareError> {
    let name = &config.project_name;
    if name.trim().is_empty()
        || name == "."
        || name == ".."
        || name.chars().any(|character| {
            character == '/' || character == '\\' || character == ':' || character.is_control()
        })
    {
        return Err(ShareError::InvalidConfig(
            "project name must be a safe filename without path separators or control characters"
                .to_string(),
        ));
    }
    Ok(config
        .workspace_root
        .join(format!("{}-web.zip", config.project_name)))
}

fn cmd_zip(config: &ShareConfig) -> i32 {
    let zip_path = match zip_path_for(config) {
        Ok(path) => path,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let bundle = match export_html(config) {
        Ok(o) => o.bundle,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    match create_zip(&bundle.dir, &zip_path) {
        Ok(info) => {
            println!(
                "zip: {} ({} bytes, {} files)",
                info.path.display(),
                info.bytes,
                info.entries.len()
            );
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn cmd_serve(config: &ShareConfig) -> i32 {
    let dir = config.export_dir();
    match LocalServer::serve_dir(&dir, LOADER_PAGE) {
        Ok(server) => {
            println!("serving {} on:", dir.display());
            println!("  local: {}", server.url());
            match server.lan_url() {
                Some(lan) => println!("  LAN:   {lan}"),
                None => println!("  LAN:   (no LAN address detected)"),
            }
            println!("press Ctrl-C to stop.");
            // Block until killed; the server thread serves meanwhile.
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn cmd_publish(config: &ShareConfig, dry_run: bool) -> i32 {
    let zip_path = match zip_path_for(config) {
        Ok(path) => path,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if dry_run {
        return match publish_dry_run(config, &zip_path) {
            Ok(text) => {
                println!("dry run — would execute:\n  {text}");
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    // Real publish: export + zip first so the flow is one click.
    if cmd_export(config) != 0 {
        return 1;
    }
    let bundle = config.export_dir();
    match create_zip(&bundle, &zip_path) {
        Ok(info) => println!("zip: {} ({} bytes)", info.path.display(), info.bytes),
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    }
    let uploader = ButlerUploader::from_config(config);
    match publish(config, &zip_path, &uploader) {
        Ok(outcome) => {
            println!("published to {}", outcome.target);
            if let Some(url) = outcome.url {
                println!("play it at {url}");
            }
            println!("{}", outcome.detail);
            0
        }
        Err(ShareError::KeyMissing(msg)) => {
            eprintln!("{msg}");
            1
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

// Keep the itch URL helper referenced so the CLI stays honest
// about where a published game lives.
#[allow(dead_code)]
fn _project_url(config: &ShareConfig) -> Option<String> {
    Some(itch_project_url(
        config.itch_user.as_deref()?,
        &config.itch_project_slug(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_path_rejects_traversal_and_absolute_project_names() {
        let workspace = PathBuf::from("/tmp/share-workspace");
        for name in [
            "../outside",
            "/tmp/outside",
            r#"..\outside"#,
            r#"C:\outside"#,
            "",
            "   ",
        ] {
            let config = ShareConfig::new(&workspace, name);
            let error = zip_path_for(&config).unwrap_err();
            assert!(
                matches!(&error, ShareError::InvalidConfig(_)),
                "{name:?}: {error}"
            );
        }
    }

    #[test]
    fn zip_path_keeps_safe_project_names_inside_workspace() {
        let config = ShareConfig::new("/tmp/share-workspace", "my-game");
        assert_eq!(
            zip_path_for(&config).unwrap(),
            PathBuf::from("/tmp/share-workspace/my-game-web.zip")
        );
    }
}
