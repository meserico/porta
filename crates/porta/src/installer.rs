//! Installs a downloaded update. After a success the new version has been started (or its installer
//! has), and Porta must exit right away.
use porta_core::update::{Pending, Updater};

/// Whether this copy of Porta can replace itself; otherwise updates are only announced.
pub fn can_install() -> bool {
    #[cfg(target_os = "macos")]
    return macos::bundle().is_some_and(|b| macos::team_id(&b).is_some());
    #[cfg(target_os = "linux")]
    return appimage::path().is_some_and(|p| appimage::is_replaceable(&p));
    #[cfg(windows)]
    true
}

#[cfg(target_os = "macos")]
pub fn install(update: &Pending, updater: &Updater) -> Result<(), String> {
    macos::install(update, updater)
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// Porta.app that contains the running program; None when started from a build folder.
    pub fn bundle() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let app = exe.parent()?.parent()?.parent()?;
        (exe.parent()?.ends_with("Contents/MacOS") && app.extension()? == "app").then(|| app.to_path_buf())
    }

    /// Team in the signature of a bundle; None when it is unsigned or signed ad hoc.
    pub fn team_id(bundle: &Path) -> Option<String> {
        let out = Command::new("codesign").arg("-dv").arg(bundle).output().ok()?;
        let text = String::from_utf8_lossy(&out.stderr).into_owned();
        let team = text.lines().find_map(|l| l.strip_prefix("TeamIdentifier="))?.trim();
        (team.len() == 10 && team.chars().all(|c| c.is_ascii_alphanumeric())).then(|| team.to_string())
    }

    fn run(cmd: &mut Command) -> Result<(), String> {
        let name = cmd.get_program().to_string_lossy().into_owned();
        let out = cmd.output().map_err(|e| format!("{name}: {e}"))?;
        if out.status.success() { Ok(()) } else { Err(format!("{name} failed: {}", String::from_utf8_lossy(&out.stderr).trim())) }
    }

    /// Mounts the DMG, checks that its app comes from the same developer as the installed one, puts it
    /// in place of the running bundle and opens it.
    pub fn install(update: &Pending, updater: &Updater) -> Result<(), String> {
        let bundle = bundle().ok_or("Porta is not running from an app bundle")?;
        let team = team_id(&bundle).ok_or("this build of Porta is not signed with a Developer ID")?;
        let parent = bundle.parent().ok_or("invalid location")?;
        let (staged, old) = (parent.join(".Porta-update.app"), parent.join(".Porta-old.app"));
        let mount = std::env::temp_dir().join(format!("porta-update-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir(&mount).map_err(|e| e.to_string())?;
        run(Command::new("hdiutil").arg("attach").arg(&update.package).args(["-nobrowse", "-readonly", "-noautoopen", "-quiet", "-mountpoint"]).arg(&mount))?;
        let stage = || {
            let app = std::fs::read_dir(&mount)
                .map_err(|e| e.to_string())?
                .flatten()
                .map(|e| e.path())
                .find(|p| p.extension().is_some_and(|e| e == "app"))
                .ok_or("the update contains no app")?;
            let rule = format!("-R=anchor apple generic and certificate leaf[subject.OU] = \"{team}\"");
            run(Command::new("codesign").args(["--verify", "--deep", "--strict", &rule]).arg(&app))?;
            let _ = std::fs::remove_dir_all(&staged);
            run(Command::new("ditto").arg(&app).arg(&staged))
        };
        let result = stage();
        let _ = run(Command::new("hdiutil").arg("detach").arg(&mount).args(["-quiet", "-force"]));
        let _ = std::fs::remove_dir(&mount);
        result?;

        let _ = std::fs::remove_dir_all(&old);
        std::fs::rename(&bundle, &old).map_err(|e| e.to_string())?;
        if let Err(e) = std::fs::rename(&staged, &bundle) {
            let _ = std::fs::rename(&old, &bundle);
            return Err(e.to_string());
        }
        let _ = std::fs::remove_dir_all(&old);
        updater.clear();
        run(Command::new("open").arg("-n").arg(&bundle))
    }
}

/// Starts the installer in update mode: it asks for elevation, shows only its progress and starts
/// Porta again when it is done.
#[cfg(windows)]
pub fn install(update: &Pending, updater: &Updater) -> Result<(), String> {
    // The updates folder is cleared before the installer runs.
    let installer = std::env::temp_dir().join(update.package.file_name().ok_or("invalid package")?);
    std::fs::copy(&update.package, &installer).map_err(|e| e.to_string())?;
    // PowerShell starts it through the shell, which shows the elevation prompt; it fails when declined.
    let command = format!("Start-Process -FilePath '{}' -ArgumentList '/UPDATE'", installer.display().to_string().replace('\'', "''"));
    let status = std::process::Command::new("powershell")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &format!("$ErrorActionPreference='Stop'; {command}")])
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("the installer was not started".into());
    }
    updater.clear();
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn install(update: &Pending, updater: &Updater) -> Result<(), String> {
    let image = appimage::path().ok_or("Porta is not running from an AppImage")?;
    appimage::replace(&image, &update.package).map_err(|e| e.to_string())?;
    updater.clear();
    let mut new = std::process::Command::new(&image);
    // Set by the running AppImage for itself.
    for name in ["APPIMAGE", "APPDIR", "ARGV0", "OWD"] {
        new.env_remove(name);
    }
    new.spawn().map(drop).map_err(|e| e.to_string())
}

#[cfg(target_os = "linux")]
mod appimage {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    /// The AppImage this program runs from; None for a build or a package of a distribution.
    pub fn path() -> Option<PathBuf> {
        let image = PathBuf::from(std::env::var_os("APPIMAGE")?);
        // The variable is inherited by programs that an AppImage starts: check that it is about Porta.
        let mounted = std::env::current_exe().ok()?.starts_with(std::env::var_os("APPDIR")?);
        (mounted && image.is_file()).then_some(image)
    }

    fn staged(image: &Path) -> PathBuf {
        image.with_file_name(".Porta-update.AppImage")
    }

    /// Whether the folder of the image is writable.
    pub fn is_replaceable(image: &Path) -> bool {
        let probe = staged(image);
        std::fs::File::create(&probe).is_ok() && std::fs::remove_file(&probe).is_ok()
    }

    /// Puts the new image in place of the old one in a single step. The running program keeps the
    /// old file open.
    pub fn replace(image: &Path, package: &Path) -> std::io::Result<()> {
        let new = staged(image);
        let result = std::fs::copy(package, &new)
            .and_then(|_| std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)))
            .and_then(|_| std::fs::rename(&new, image));
        if result.is_err() {
            let _ = std::fs::remove_file(&new);
        }
        result
    }

    #[test]
    fn replaces_the_image() {
        let dir = std::env::temp_dir().join(format!("porta-test-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir(&dir).unwrap();
        let (image, package) = (dir.join("Porta.AppImage"), dir.join("new"));
        std::fs::write(&image, "old").unwrap();
        std::fs::write(&package, "new").unwrap();
        assert!(is_replaceable(&image));
        replace(&image, &package).unwrap();
        assert_eq!(std::fs::read(&image).unwrap(), b"new");
        assert_eq!(std::fs::metadata(&image).unwrap().permissions().mode() & 0o777, 0o755);
        assert!(replace(&image, &dir.join("missing")).is_err() && image.exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
