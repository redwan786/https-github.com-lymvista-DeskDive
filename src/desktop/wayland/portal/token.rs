use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub(super) fn path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".local/state")))?;
    Some(state.join("deskdive/portal-token"))
}

pub(super) fn save(path: &Path, token: &str) -> io::Result<()> {
    let dir = path.parent().unwrap();
    std::fs::create_dir_all(dir)?;
    // A restore token is single-use. Replace it atomically, always with mode 0600.
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(token.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn replacing_a_restore_token_keeps_it_private() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("deskdive/portal-token");
        save(&path, "first").unwrap();
        save(&path, "next").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "next");
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}
