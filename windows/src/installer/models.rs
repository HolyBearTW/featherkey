//! The built-in model set. `MODEL-SOURCES.json` in the package lists each upstream file with its
//! size and SHA-256. The offline installer carries them; the online one leaves them out, and the
//! install takes each file from the current install when it is unchanged, otherwise from the
//! folder the setup window downloaded it to (named by its SHA-256). Every placed file is hashed
//! again where it landed, under the admin-only install folder.
use super::{digest, progress, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const FOLDER: &str = "data/models/builtin";

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Asset {
    pub release: String,
    pub filename: String,
    pub size: u64,
    pub sha256: String,
}

impl Asset {
    fn relative(&self) -> PathBuf {
        Path::new(FOLDER).join(&self.filename)
    }
    fn matches(&self, path: &Path) -> bool {
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == self.size)
            && digest(path).is_ok_and(|hash| hash == self.sha256)
    }
}

/// The built-in assets the package's MODEL-SOURCES.json lists.
pub fn listed(package: &Path) -> Result<Vec<Asset>> {
    let text = fs::read_to_string(package.join("MODEL-SOURCES.json"))?;
    let json: serde_json::Value = serde_json::from_str(&text)?;
    let assets = json["builtin"]["assets"]
        .as_array()
        .ok_or("MODEL-SOURCES.json 缺少內建模型清單。")?;
    let mut out = Vec::new();
    for asset in assets {
        let text = |name: &str| asset[name].as_str().map(str::to_owned);
        let (Some(release), Some(filename), Some(size), Some(sha256)) = (
            text("release"),
            text("filename"),
            asset["size"].as_u64(),
            text("sha256"),
        ) else {
            return Err("MODEL-SOURCES.json 的內建模型資料不完整。".into());
        };
        let plain = Path::new(&filename)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
            && !filename.contains(['/', '\\']);
        if !plain
            || sha256.len() != 64
            || !sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(format!("MODEL-SOURCES.json 的內建模型項目不合法：{filename}").into());
        }
        out.push(Asset {
            release,
            filename,
            size,
            sha256,
        });
    }
    if out.is_empty() {
        return Err("MODEL-SOURCES.json 沒有列出內建模型。".into());
    }
    Ok(out)
}

/// A package carries either the whole built-in set (offline) or none of it (online).
pub fn check_package(listed_files: &[PathBuf], assets: &[Asset]) -> Result<()> {
    let carried = assets
        .iter()
        .filter(|a| listed_files.contains(&a.relative()))
        .count();
    if carried != 0 && carried != assets.len() {
        return Err("安裝包只帶了部分內建模型。".into());
    }
    Ok(())
}

/// What neither the package nor the current install can supply: the files to download.
pub fn needed(package: &Path, installed: Option<&Path>) -> Result<Vec<Asset>> {
    Ok(listed(package)?
        .into_iter()
        .filter(|asset| {
            !package.join(asset.relative()).is_file()
                && !installed.is_some_and(|root| asset.matches(&root.join(asset.relative())))
        })
        .collect())
}

/// Puts every built-in model file into the staged version, verifying each where it landed.
pub fn place(
    package: &Path,
    downloads: Option<&Path>,
    installed: Option<&Path>,
    binaries: &Path,
) -> Result<()> {
    let assets = listed(package)?;
    progress::step("Models", "started", "");
    for (done, asset) in assets.iter().enumerate() {
        let destination = binaries.join(asset.relative());
        fs::create_dir_all(destination.parent().unwrap())?;
        if !destination.exists() {
            let previous = installed
                .map(|root| root.join(asset.relative()))
                .filter(|path| asset.matches(path));
            let downloaded = downloads
                .map(|folder| folder.join(&asset.sha256))
                .filter(|path| path.is_file());
            if let Some(previous) = previous {
                // Unchanged since the current install: share the file instead of a second copy.
                if fs::hard_link(&previous, &destination).is_err() {
                    fs::copy(&previous, &destination)?;
                }
            } else if let Some(downloaded) = downloaded {
                fs::copy(&downloaded, &destination)?;
            } else {
                return Err(format!(
                    "缺少內建模型 {}。請從安裝畫面重新安裝讓它下載，或改用離線安裝檔。",
                    asset.filename
                )
                .into());
            }
        }
        if !asset.matches(&destination) {
            let _ = fs::remove_file(&destination);
            return Err(format!("內建模型 {} 的大小或 SHA-256 不符。", asset.filename).into());
        }
        progress::count("Models", done + 1, assets.len());
    }
    progress::step("Models", "succeeded", "");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(bytes))
    }
    /// A fresh folder per test; the tests run in parallel inside one process.
    fn scratch(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("featherkey-models-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }
    fn package(root: &Path, files: &[(&str, &[u8])]) {
        let assets: Vec<_> = files
            .iter()
            .map(|(name, bytes)| {
                serde_json::json!({"role":"x","release":"r","filename":name,"size":bytes.len(),"sha256":sha(bytes)})
            })
            .collect();
        fs::create_dir_all(root).unwrap();
        fs::write(
            root.join("MODEL-SOURCES.json"),
            serde_json::json!({"format":2,"builtin":{"id":"builtin","assets":assets}}).to_string(),
        )
        .unwrap();
    }

    #[test]
    fn an_update_reuses_unchanged_models_and_downloads_only_the_changed_one() {
        let root = scratch("reuse");
        let (pkg, old, downloads, new) = (
            root.join("pkg"),
            root.join("old"),
            root.join("dl"),
            root.join("new"),
        );
        package(&pkg, &[("a.sjlm", b"same"), ("b.sjc", b"changed")]);
        fs::create_dir_all(old.join(FOLDER)).unwrap();
        fs::write(old.join(FOLDER).join("a.sjlm"), b"same").unwrap();
        fs::write(old.join(FOLDER).join("b.sjc"), b"older").unwrap();

        let missing = needed(&pkg, Some(&old)).unwrap();
        assert_eq!(
            missing
                .iter()
                .map(|a| a.filename.as_str())
                .collect::<Vec<_>>(),
            ["b.sjc"]
        );

        // Without the download the install stops before touching anything else.
        assert!(place(&pkg, Some(&downloads), Some(&old), &new).is_err());

        fs::create_dir_all(&downloads).unwrap();
        fs::write(downloads.join(sha(b"changed")), b"changed").unwrap();
        fs::remove_dir_all(&new).unwrap();
        place(&pkg, Some(&downloads), Some(&old), &new).unwrap();
        assert_eq!(fs::read(new.join(FOLDER).join("a.sjlm")).unwrap(), b"same");
        assert_eq!(
            fs::read(new.join(FOLDER).join("b.sjc")).unwrap(),
            b"changed"
        );
    }

    #[test]
    fn a_tampered_download_is_rejected_and_removed() {
        let root = scratch("tampered");
        let (pkg, downloads, new) = (root.join("pkg"), root.join("dl"), root.join("new"));
        package(&pkg, &[("a.sjlm", b"real")]);
        fs::create_dir_all(&downloads).unwrap();
        fs::write(downloads.join(sha(b"real")), b"fake").unwrap();
        assert!(place(&pkg, Some(&downloads), None, &new).is_err());
        assert!(!new.join(FOLDER).join("a.sjlm").exists());
    }

    #[test]
    fn an_offline_package_needs_nothing_and_a_partial_one_is_refused() {
        let root = scratch("offline");
        let pkg = root.join("pkg");
        package(&pkg, &[("a.sjlm", b"a"), ("b.sjc", b"b")]);
        fs::create_dir_all(pkg.join(FOLDER)).unwrap();
        fs::write(pkg.join(FOLDER).join("a.sjlm"), b"a").unwrap();
        fs::write(pkg.join(FOLDER).join("b.sjc"), b"b").unwrap();
        assert!(needed(&pkg, None).unwrap().is_empty());
        let assets = listed(&pkg).unwrap();
        let all: Vec<_> = assets.iter().map(Asset::relative).collect();
        check_package(&all, &assets).unwrap();
        check_package(&[], &assets).unwrap();
        assert!(check_package(&all[..1], &assets).is_err());
    }

    #[test]
    fn a_listed_file_name_cannot_leave_the_model_folder() {
        let root = scratch("escape");
        package(&root, &[("../x.dll", b"x")]);
        assert!(listed(&root).is_err());
    }
}
