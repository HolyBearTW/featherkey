//! Model packages are published only after complete source validation.
//! The validation lives in shanjie_shell::models; this keeps the Windows folders, retirement and C ABI.
//!
//! Packages the settings download are machine-wide, in the install folder beside the versions, and only the
//! elevated manager writes them (`add`). Packages earlier versions downloaded into the user folder stay usable.
use serde::Serialize;
use shanjie_shell::models::Installed;
pub use shanjie_shell::models::{valid_id, BUILTIN};
use std::{fs, path::{Path, PathBuf}};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
/// The machine-wide folder's name inside the install folder; updates keep it, uninstall removes it.
pub const MACHINE_FOLDER: &str = "models";
/// The user folder's packages, from versions before models moved to the install folder.
pub fn root() -> PathBuf {
    crate::profile::folder().join("Models")
}
/// Isolated verification keeps it inside the test profile, so no test reads or writes Program Files.
pub fn machine_root() -> PathBuf {
    if std::env::var("SHANJIE_TEST_PROFILE").as_deref() == Ok("1") {
        return crate::profile::folder().join("MachineModels");
    }
    crate::installer::install_root().join(MACHINE_FOLDER)
}
/// Where packages are looked up, the machine-wide folder first.
fn roots() -> [PathBuf; 2] {
    [machine_root(), root()]
}
pub fn checked(folder: &Path) -> Result<Installed> {
    shanjie_shell::models::checked(folder)
}
/// A package as the settings list it: where it is, for change times and removal.
#[derive(Serialize)]
pub struct Listed {
    #[serde(flatten)]
    pub item: Installed,
    pub folder: PathBuf,
}
pub fn listed() -> Vec<Listed> {
    let mut out: Vec<Listed> = Vec::new();
    for root in roots() {
        for item in shanjie_shell::models::scan(&root) {
            if !out.iter().any(|m| m.item.spec.id == item.spec.id) {
                let folder = root.join(&item.spec.id);
                out.push(Listed { item, folder });
            }
        }
    }
    out.sort_by(|a, b| a.item.spec.id.cmp(&b.item.spec.id));
    out
}
pub fn scan() -> Vec<Installed> {
    listed().into_iter().map(|m| m.item).collect()
}
pub fn resolve(data: &Path, id: &str) -> PathBuf {
    let builtin = shanjie_shell::models::builtin(data);
    roots()
        .iter()
        .map(|root| shanjie_shell::models::resolve(root, data, id))
        .find(|path| *path != builtin)
        .unwrap_or(builtin)
}
/// Files a download folder may hold: the receipt and the package's own files, none nested.
const MAX_FILES: usize = 32;
/// Adds the package `source` holds (a user-writable download folder) to the machine-wide folder. Its files are
/// copied into a folder only administrators can write before anything is checked, so what is validated is
/// what gets published. The prediction index is built for `data`, the installed version's data.
pub fn add(source: &Path, data: &Path) -> Result<Installed> {
    let root = machine_root();
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let work = format!("add-{}-{stamp:x}", std::process::id());
    let stage = root.join(".staging").join(&work);
    fs::create_dir_all(&stage)?;
    let result = (|| -> Result<Installed> {
        if fs::symlink_metadata(source)?.file_type().is_symlink() {
            return Err("下載資料夾不可為符號連結。".into());
        }
        let mut count = 0;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            count += 1;
            if count > MAX_FILES {
                return Err("下載資料夾的檔案過多。".into());
            }
            let name = entry.file_name();
            shanjie_shell::models::regular(&entry.path()).map_err(|_| "下載資料夾只能有一般檔案。")?;
            fs::copy(entry.path(), stage.join(name))?;
        }
        shanjie_shell::models::prepare(&root, &work)
    })();
    let _ = fs::remove_dir_all(&stage);
    let _ = fs::remove_dir(root.join(".staging"));
    let item = result?;
    index(&root.join(&item.spec.id), &item, data);
    Ok(item)
}
/// Writes the package's prediction index for `data`; the core cannot write the install folder. Best effort:
/// without one the core builds the tables in memory.
fn index(folder: &Path, item: &Installed, data: &Path) {
    let model = shanjie_shell::models::model_file(folder, item);
    let written = shanjie_core::predidx::build_image(data, &model)
        .and_then(|image| shanjie_core::lexbin::write_atomic(&model.with_file_name(shanjie_core::predidx::FILE), &image));
    if let Err(error) = written {
        eprintln!("未能建立「{}」的預測索引：{error}", item.spec.name);
        crate::runtime_log::io("models.index", &std::io::Error::other(error));
    }
}
/// After an update, the machine-wide packages get indexes for the new version's data.
pub fn reindex(data: &Path) {
    let root = machine_root();
    for item in shanjie_shell::models::scan(&root) {
        index(&root.join(&item.spec.id), &item, data);
    }
}
/// Removes a machine-wide package. The settings offer it only after switching away from it.
pub fn remove(id: &str) -> Result<()> {
    if !valid_id(id) || id == BUILTIN {
        return Err("無效的模型識別。".into());
    }
    let folder = machine_root().join(id);
    if fs::symlink_metadata(&folder)?.file_type().is_symlink() {
        return Err("模型資料夾不可為符號連結。".into());
    }
    // A running core may still map the package; what it holds goes at the next restart.
    crate::installer::remove_tree(&folder)?;
    Ok(())
}
/// After an update, a chosen package this version no longer validates is replaced by the built-in set,
/// and `model-retired.txt` beside the profile names it for the settings to show once. A package that
/// still validates stays chosen; the settings point out the new built-in set instead.
pub fn retire_unsupported(profile: &Path) -> Result<()> {
    retire_unless(profile, |id| scan().iter().any(|m| m.spec.id == id))
}
fn retire_unless(profile: &Path, usable: impl Fn(&str) -> bool) -> Result<()> {
    if !profile.exists() {
        return Ok(());
    }
    let id = crate::profile::load(profile)?.model_id();
    if id == BUILTIN || usable(&id) {
        return Ok(());
    }
    crate::profile::set_model(profile, BUILTIN)?;
    fs::write(profile.with_file_name("model-retired.txt"), id)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_package_this_version_cannot_read_is_replaced() {
        let root = std::env::temp_dir().join(format!("shanjie-model-retire-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let profile = root.join("profile.ini");
        let saved = "[profile]\nschema=8\n[engine]\nmodel_id=model-v5-classes-v3\n[appearance]\nfont_size=24\n";
        fs::write(&profile, saved).unwrap();
        retire_unless(&profile, |_| true).unwrap();
        assert_eq!(fs::read_to_string(&profile).unwrap(), saved);
        assert!(!root.join("model-retired.txt").exists());
        retire_unless(&profile, |_| false).unwrap();
        let doc = crate::profile::load(&profile).unwrap();
        assert_eq!(doc.model_id(), BUILTIN);
        assert_eq!(doc.number("appearance", "font_size", 0), 24);
        assert_eq!(fs::read_to_string(root.join("model-retired.txt")).unwrap(), "model-v5-classes-v3");
        fs::remove_dir_all(root).unwrap();
    }
}
#[no_mangle]
pub extern "C" fn sj_models_scan() -> *mut std::ffi::c_char {
    std::ffi::CString::new(serde_json::to_string(&listed()).unwrap())
        .unwrap()
        .into_raw()
}
#[no_mangle]
pub extern "C" fn sj_models_machine_root() -> *mut std::ffi::c_char {
    std::ffi::CString::new(machine_root().to_string_lossy().into_owned())
        .unwrap()
        .into_raw()
}
#[no_mangle]
pub extern "C" fn sj_models_errors() -> *mut std::ffi::c_char {
    let errors: Vec<String> = roots()
        .iter()
        .flat_map(|root| shanjie_shell::models::errors(root))
        .take(8)
        .collect();
    std::ffi::CString::new(serde_json::to_string(&errors).unwrap())
        .unwrap()
        .into_raw()
}
#[no_mangle]
pub unsafe extern "C" fn sj_catalog_validate(text:*const std::ffi::c_char)->*mut std::ffi::c_char{
    let result=(||->Result<String>{
        if text.is_null(){return Err("缺少清單".into());}
        let c=shanjie_shell::catalog::parse(std::ffi::CStr::from_ptr(text).to_bytes())?;
        Ok(serde_json::to_string(&c)?)
    })();
    match result{Ok(s)=>std::ffi::CString::new(s).unwrap().into_raw(),Err(e)=>{crate::bridge::failure(e);std::ptr::null_mut()}}
}
