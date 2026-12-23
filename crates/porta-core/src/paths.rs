use std::path::{Path, PathBuf};
use std::sync::LazyLock;

static DATA: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = if crate::demo::is_enabled() {
        std::env::temp_dir().join("porta-demo")
    } else {
        dirs::config_dir().unwrap_or_else(std::env::temp_dir).join("Porta")
    };
    create(dir)
});
static LANGUAGES: LazyLock<PathBuf> = LazyLock::new(|| create(DATA.join("languages")));

/// Same folder as the .NET versions of Porta, so profiles and settings carry over.
pub fn data_dir() -> &'static Path {
    &DATA
}

/// Drop additional "xx-YY.json" files here to add or override languages.
pub fn languages_dir() -> &'static Path {
    &LANGUAGES
}

fn create(dir: PathBuf) -> PathBuf {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    let _ = b.create(&dir);
    dir
}

/// Writes a file readable only by the current user, replacing the old one atomically.
pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    // NamedTempFile creates the file with mode 0600.
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}
