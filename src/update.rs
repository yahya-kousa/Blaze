use semver::Version;
use sha2::{Digest, Sha256};
use std::{
    env, fs, io,
    path::Path,
    process::{Command, Stdio},
};

const LATEST: &str = "https://api.github.com/repos/yahya-kousa/Blaze/releases/latest";

fn download(url: &str) -> io::Result<Vec<u8>> {
    let result = Command::new("curl")
        .args([
            "-q",
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--max-time",
            "120",
            "--max-filesize",
            "67108864",
            url,
        ])
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| io::Error::other(format!("Cannot run curl: {e}")))?;
    if !result.status.success() {
        return Err(io::Error::other(format!("Download failed for {url}")));
    }
    Ok(result.stdout)
}

pub fn run() -> io::Result<()> {
    if !cfg!(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )) {
        return Err(io::Error::other("Updates require Linux x86_64 or aarch64"));
    }
    let exe = env::current_exe()?;
    let current = Version::parse(env!("CARGO_PKG_VERSION")).map_err(io::Error::other)?;
    println!("Checking GitHub for updates to Blaze {current}…");
    let release: serde_json::Value = serde_json::from_slice(&download(LATEST)?)?;
    let latest = release["tag_name"]
        .as_str()
        .and_then(|s| s.strip_prefix('v'))
        .and_then(|v| Version::parse(v).ok())
        .filter(|v| v.pre.is_empty() && v.build.is_empty())
        .ok_or_else(|| io::Error::other("Expected a stable vX.Y.Z release"))?;
    if latest <= current {
        println!("Already up to date (latest release {latest}).");
        return Ok(());
    }
    println!("Updating {} to {latest}…", exe.display());
    install(&exe, &latest, download)?;
    println!("Updated Blaze to {latest}. Restart open editors to use it.");
    Ok(())
}

fn install(
    exe: &Path,
    version: &Version,
    fetch: impl Fn(&str) -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    // Stage beside the executable so rename is atomic, even with /tmp on another mount.
    let stage = tempfile::tempdir_in(exe.parent().unwrap())?;
    let package = format!("blaze-linux-{}", env::consts::ARCH);
    let name = format!("{package}.tar.gz");
    let url = format!("https://github.com/yahya-kousa/Blaze/releases/download/v{version}/{name}");
    let checksum = fetch(&format!("{url}.sha256"))?;
    let bytes = fetch(&url)?;
    let expected = format!("{:x}  {name}\n", Sha256::digest(&bytes));
    if checksum != expected.as_bytes() {
        return Err(io::Error::other(
            "Blaze archive failed SHA-256 verification",
        ));
    }
    let archive = stage.path().join("release.tar.gz");
    fs::write(&archive, bytes)?;
    let candidate = stage.path().join("blaze");
    // Extract only the binary as bytes. Never unpack paths or run the installer.
    let status = Command::new("tar")
        .env_remove("TAR_OPTIONS")
        .arg("-xOzf")
        .arg(archive)
        .arg(format!("{package}/blaze"))
        .stdout(fs::File::create(&candidate)?)
        .status()
        .map_err(|e| io::Error::other(format!("Cannot run tar: {e}")))?;
    if !status.success() {
        return Err(io::Error::other("Could not extract Blaze"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&candidate, fs::Permissions::from_mode(0o755))?;
    }
    let check = Command::new(&candidate).arg("--version").output()?;
    if !check.status.success() || check.stdout != format!("blaze {version}\n").as_bytes() {
        return Err(io::Error::other(
            "Downloaded Blaze failed its version check",
        ));
    }
    fs::rename(candidate, exe)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn only_replace_after_checksum_and_version_match() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let exe = root.path().join("blaze");
        fs::write(&exe, "original")?;
        let package = format!("blaze-linux-{}", env::consts::ARCH);
        let dir = root.path().join(&package);
        fs::create_dir(&dir)?;
        fs::write(dir.join("blaze"), "#!/bin/sh\necho blaze 1.2.3\n")?;
        let archive = Command::new("tar")
            .current_dir(root.path())
            .args(["-czf", "-", &package])
            .output()?;
        assert!(archive.status.success());
        let bytes = archive.stdout;
        let fetch = |url: &str| {
            if url.ends_with(".sha256") {
                Ok(format!("{:x}  {package}.tar.gz\n", Sha256::digest(&bytes)).into_bytes())
            } else {
                Ok(bytes.clone())
            }
        };
        let version = Version::new(1, 2, 3);
        assert!(install(&exe, &version, |_| Ok(vec![])).is_err());
        assert_eq!(fs::read(&exe)?, b"original");
        assert!(install(&exe, &Version::new(1, 2, 4), fetch).is_err());
        assert_eq!(fs::read(&exe)?, b"original");
        install(&exe, &version, fetch)?;
        assert_eq!(
            Command::new(exe).arg("--version").output()?.stdout,
            b"blaze 1.2.3\n"
        );
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
#[ignore = "downloads and runs the published Linux binary"]
fn published_archive_installs() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let exe = root.path().join("blaze");
    fs::write(&exe, "original")?;
    install(&exe, &Version::new(0, 1, 1), download)
}
