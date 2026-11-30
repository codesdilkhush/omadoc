use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let output = Command::new("pkg-config")
        .args(["--libs", "poppler-glib", "libarchive", "pangocairo", "cairo"])
        .output()
        .expect("pkg-config failed; ensure poppler-glib, libarchive, pango, and cairo are installed");

    if !output.status.success() {
        panic!(
            "pkg-config error: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    for flag in stdout.split_whitespace() {
        if let Some(lib) = flag.strip_prefix("-l") {
            println!("cargo:rustc-link-lib={lib}");
        } else if let Some(dir) = flag.strip_prefix("-L") {
            println!("cargo:rustc-link-search=native={dir}");
        }
    }
}
