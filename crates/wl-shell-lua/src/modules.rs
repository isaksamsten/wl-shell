//! Finding modules on a search path, the way Lua's `package.path` does
//! with `?.lua;?/init.lua`: module `a.b` is `a/b.lua`, else
//! `a/b/init.lua`, in the first folder of the path that has either.
//! `require` finds modules this way ([`Settings::dirs`]), and hosts find
//! plugins the same way: plugin `name` is the module `name`.
//!
//! [`Settings::dirs`]: crate::Settings::dirs

use std::path::{Path, PathBuf};

/// Whether `name` can name a module: letters, digits, `-`, `_`, and
/// dots between parts.
pub fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && (name.split('.')).all(|part| {
            !part.is_empty()
                && (part.chars()).all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        })
}

/// The files module `name` may be in under `dir`, in order: `?.lua`,
/// then `?/init.lua`.
pub fn files_in(dir: &Path, name: &str) -> [PathBuf; 2] {
    let rel = name.replace('.', "/");
    [
        dir.join(format!("{rel}.lua")),
        dir.join(rel).join("init.lua"),
    ]
}

/// The files module `name` may be in, in order, along `dirs`.
pub fn files(dirs: &[PathBuf], name: &str) -> Vec<PathBuf> {
    (dirs.iter()).flat_map(|dir| files_in(dir, name)).collect()
}

/// The first of module `name`'s files along `dirs` that exists.
pub fn find(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    files(dirs, name).into_iter().find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(name_ok("a") && name_ok("a.b-c_2") && name_ok("my-lib.colors"));
        for bad in ["", ".a", "a.", "a..b", "../a", "a/b", "a b", "a.lua/"] {
            assert!(!name_ok(bad), "{bad:?}");
        }
    }

    #[test]
    fn lua_style_lookup() {
        let root =
            std::env::temp_dir().join(format!("wl-shell-lua-modules-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(a.join("pkg/sub")).unwrap();
        std::fs::create_dir_all(b.join("pkg")).unwrap();
        let dirs = [a.clone(), b.clone()];
        assert_eq!(
            files(&dirs, "pkg.sub"),
            [
                a.join("pkg/sub.lua"),
                a.join("pkg/sub/init.lua"),
                b.join("pkg/sub.lua"),
                b.join("pkg/sub/init.lua"),
            ]
        );
        assert_eq!(find(&dirs, "pkg"), None);
        // A folder isn't a module; its init.lua is.
        std::fs::write(b.join("pkg/init.lua"), "").unwrap();
        assert_eq!(find(&dirs, "pkg"), Some(b.join("pkg/init.lua")));
        // An earlier folder wins, and `?.lua` before `?/init.lua`.
        std::fs::write(a.join("pkg/sub/init.lua"), "").unwrap();
        std::fs::write(b.join("pkg/sub.lua"), "").unwrap();
        assert_eq!(find(&dirs, "pkg.sub"), Some(a.join("pkg/sub/init.lua")));
        std::fs::write(a.join("pkg/sub.lua"), "").unwrap();
        assert_eq!(find(&dirs, "pkg.sub"), Some(a.join("pkg/sub.lua")));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
