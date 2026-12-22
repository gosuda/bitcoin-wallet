use std::path::{Path, PathBuf};

use anyhow::Context;
use bitcoin_hashes::{Hash, sha256};

const ARTIFACT: &str = "electrs_linux_esplora_a33e97e1a1fc63fa9c20a116bb92579bbf43b254";
const ARTIFACT_MACOS: &str = "electrs_macos_esplora_a33e97e1a1fc63fa9c20a116bb92579bbf43b254";
const LINUX_SHA256: &str = "865e26a96e8df77df01d96f2f569dcf9622fc87a8d99a9b8fe30861a4db9ddf1";
const MACOS_SHA256: &str = "2d5ff149e8a2482d3658e9b386830dfc40c8fbd7c175ca7cbac58240a9505bcd";
const DOWNLOAD_BASE: &str =
    "https://github.com/RCasatta/electrsd/releases/download/electrs_releases";

fn artifact(target_os: &str) -> (&'static str, &'static str) {
    if target_os == "linux" {
        (ARTIFACT, LINUX_SHA256)
    } else if target_os == "macos" {
        (ARTIFACT_MACOS, MACOS_SHA256)
    } else {
        panic!("regtest harness has no pinned esplora electrs artifact for this platform")
    }
}

fn download(destination: &Path, artifact: &str, expected: &str) -> anyhow::Result<()> {
    let filename = format!("{artifact}.zip");
    let archive_bytes = if let Ok(path) = std::env::var("REGTEST_ESPLORA_TARBALL_FILE") {
        std::fs::read(&path).with_context(|| format!("cannot read {path}"))?
    } else {
        let url = format!("{DOWNLOAD_BASE}/{filename}");
        let response = bitreq::get(&url)
            .send()
            .with_context(|| format!("cannot reach {url}"))?;
        anyhow::ensure!(
            response.status_code == 200,
            "{url} returned {}",
            response.status_code
        );
        response.as_bytes().to_vec()
    };

    let actual = sha256::Hash::hash(&archive_bytes).to_string();
    anyhow::ensure!(
        actual == expected,
        "{filename} sha256 is {actual}, want {expected}"
    );

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").context("OUT_DIR is unset")?);
    let archive_path = out_dir.join(&filename);
    std::fs::write(&archive_path, &archive_bytes)?;
    let output = std::process::Command::new("unzip")
        .arg("-p")
        .arg(&archive_path)
        .arg("electrs")
        .output()
        .context("failed to run unzip; install unzip and ensure it is in PATH")?;
    anyhow::ensure!(
        output.status.success(),
        "unzip failed for {}: {}",
        archive_path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = destination.with_extension("tmp");
    std::fs::write(&temporary, &output.stdout)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&temporary, destination)?;
    Ok(())
}

fn main() -> anyhow::Result<()> {
    println!("cargo:rerun-if-env-changed=ELECTRS_EXE");
    println!("cargo:rerun-if-env-changed=REGTEST_ESPLORA_TARBALL_FILE");
    if let Ok(exe) = std::env::var("ELECTRS_EXE") {
        println!("cargo:rustc-env=REGTEST_ESPLORA_ELECTRS={exe}");
        return Ok(());
    }
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").context("CARGO_CFG_TARGET_OS is unset")?;
    if target_os != "linux" && target_os != "macos" {
        println!("cargo:rustc-env=REGTEST_ESPLORA_ELECTRS=");
        println!(
            "cargo:warning=regtest electrs artifact is unavailable on this platform; Unix-only tests are disabled"
        );
        return Ok(());
    }

    let (artifact, expected) = artifact(&target_os);
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").context("OUT_DIR is unset")?);
    let destination = out_dir
        .join("esplora-electrs")
        .join(artifact)
        .join("electrs");
    if !destination.exists() {
        download(&destination, artifact, expected)?;
    }
    println!(
        "cargo:rustc-env=REGTEST_ESPLORA_ELECTRS={}",
        destination.display()
    );
    Ok(())
}
