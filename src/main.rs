#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! sigmaos-dbgsyms — debug symbol CLI.
//!
//! Usage:
//!   sigmaos-dbgsyms build-id <elf-file>
//!   sigmaos-dbgsyms lookup <hex-build-id> [debug-root]
//!   sigmaos-dbgsyms scan <debug-root> [max]
//!   sigmaos-dbgsyms urls               # debuginfod endpoints
//!   sigmaos-dbgsyms check              # probe debuginfod endpoints

use debug_symbol_management as lib;
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: sigmaos-dbgsyms <build-id|lookup|scan|urls|check> ...");
        return ExitCode::from(2);
    }
    match args[1].as_str() {
        "build-id" => {
            if args.len() < 3 {
                return ExitCode::from(2);
            }
            match lib::read_build_id(Path::new(&args[2])) {
                Some(b) => {
                    println!("{}", b.hex);
                    ExitCode::SUCCESS
                }
                None => {
                    eprintln!("no build-id");
                    ExitCode::FAILURE
                }
            }
        }
        "lookup" => {
            if args.len() < 3 {
                return ExitCode::from(2);
            }
            let root = args.get(3).map(Path::new).unwrap_or(Path::new("/"));
            let hex = args[2].trim();
            let p = lib::build_id_path(
                root,
                &lib::BuildId {
                    hex: hex.to_string(),
                    bytes: vec![],
                },
            );
            if p.exists() {
                println!("{}", p.display());
                ExitCode::SUCCESS
            } else {
                eprintln!("not found: {}", p.display());
                ExitCode::FAILURE
            }
        }
        "scan" => {
            let root = args
                .get(2)
                .map(Path::new)
                .unwrap_or(Path::new("/usr/lib/debug"));
            let max = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(500);
            let files = lib::scan_debug_root(root, max);
            println!("{} debug file(s)", files.len());
            let with_id = files.iter().filter(|f| f.build_id.is_some()).count();
            println!("{with_id} with build-id");
            for f in files.iter().take(20) {
                let id = f
                    .build_id
                    .as_ref()
                    .map(|b| b.hex[..12.min(b.hex.len())].to_string())
                    .unwrap_or_default();
                println!("  {} {} ({} bytes)", f.path.display(), id, f.size);
            }
            ExitCode::SUCCESS
        }
        "urls" => {
            let urls = lib::debuginfod_urls();
            if urls.is_empty() {
                println!("no debuginfod URLs configured");
            }
            for u in urls {
                println!("{u}");
            }
            ExitCode::SUCCESS
        }
        "check" => {
            let urls = lib::debuginfod_urls();
            if urls.is_empty() {
                println!("no URLs configured");
                return ExitCode::SUCCESS;
            }
            for (u, ok) in lib::check_debuginfod(&urls) {
                println!("{} {}", if ok { "OK " } else { "FAIL" }, u);
            }
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("usage: sigmaos-dbgsyms <build-id|lookup|scan|urls|check> ...");
            ExitCode::from(2)
        }
    }
}
