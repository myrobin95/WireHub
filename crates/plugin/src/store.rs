use crate::driver::{ABI_MAJOR, ABI_MINOR, DynamicDriver};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Semaphore;
use wirehub_core::DriverRegistry;

const MAX_LIBRARY_SIZE: u64 = 64 * 1024 * 1024;

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub target: String,
    pub abi_major: u32,
    pub abi_minor: u32,
    pub library: String,
    sha256: String,
    #[serde(default)]
    pub writable: bool,
    #[serde(default = "enabled")]
    pub enabled: bool,
}

fn enabled() -> bool {
    true
}

impl Manifest {
    fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?.take(16_385);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 16_384, "插件清单超过 16 KiB");
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn validate(&self) -> Result<()> {
        validate_id(&self.id)?;
        ensure!(
            !self.name.trim().is_empty() && self.name.chars().count() <= 80,
            "无效插件名称"
        );
        ensure!(
            valid_version(&self.version),
            "插件版本应为 X.Y.Z 或 X.Y.Z-dev.N"
        );
        ensure!(
            self.target == format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS),
            "插件目标与此平台不匹配：{}",
            self.target
        );
        ensure!(
            self.abi_major == ABI_MAJOR && self.abi_minor == ABI_MINOR,
            "不兼容的插件 ABI 版本"
        );
        ensure!(safe_filename(&self.library), "无效插件动态库文件名");
        let library = Path::new(&self.library);
        ensure!(
            library.extension().and_then(|extension| extension.to_str())
                == Some(std::env::consts::DLL_EXTENSION),
            "插件动态库扩展名与此平台不匹配"
        );
        ensure!(
            self.sha256.len() == 64 && self.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "插件 SHA-256 格式无效"
        );
        Ok(())
    }

    fn verify(&self, library: &Path) -> Result<()> {
        let mut file = File::open(library)?;
        let mut hash = Sha256::new();
        let size = io::copy(&mut file.by_ref().take(MAX_LIBRARY_SIZE + 1), &mut hash)?;
        ensure!(size <= MAX_LIBRARY_SIZE, "插件动态库超过 64 MiB");
        ensure!(
            self.sha256
                .eq_ignore_ascii_case(&format!("{:x}", hash.finalize())),
            "插件动态库 SHA-256 不匹配"
        );
        Ok(())
    }
}

fn validate_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= 48
            && id.as_bytes()[0].is_ascii_alphanumeric()
            && id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            && safe_filename(id),
        "插件 ID 仅允许小写字母、数字和连字符"
    );
    Ok(())
}

fn valid_version(version: &str) -> bool {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let (base, development) = version
        .split_once("-dev.")
        .map_or((version, None), |(base, dev)| (base, Some(dev)));
    let parts: Vec<_> = base.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| digits(part))
        && development.is_none_or(|sequence| {
            digits(sequence) && sequence.parse::<u64>().is_ok_and(|number| number > 0)
        })
}

fn safe_filename(name: &str) -> bool {
    !name.contains(['/', '\\', ':'])
        && !name.ends_with([' ', '.'])
        && matches!(
            Path::new(name).components().collect::<Vec<_>>().as_slice(),
            [Component::Normal(_)]
        )
}

pub struct PluginEntry {
    pub id: String,
    pub label: String,
    pub enabled: bool,
}

#[derive(Clone)]
pub struct PluginStore(PathBuf);

impl PluginStore {
    pub fn new(directory: PathBuf) -> Self {
        Self(directory)
    }

    pub fn for_user() -> Result<Self> {
        #[cfg(windows)]
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        #[cfg(not(windows))]
        let local = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|directory| directory.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            });
        Ok(Self(
            local
                .context("无法确定本机插件目录")?
                .join("WireHub/plugins"),
        ))
    }

    /// Installs a manifest and content-addressed binary without executing the plugin.
    pub fn install(&self, manifest_path: &Path) -> Result<String> {
        let mut manifest = Manifest::open(manifest_path)?;
        manifest.validate()?;
        let folder = self.0.join(&manifest.id);
        let source = manifest_path
            .parent()
            .context("找不到插件包目录")?
            .join(&manifest.library);
        let mut input = File::open(&source)?;
        ensure!(
            input.metadata()?.len() <= MAX_LIBRARY_SIZE,
            "插件动态库超过 64 MiB"
        );
        fs::create_dir_all(&folder)?;
        let mut binary = tempfile::NamedTempFile::new_in(&folder)?;
        io::copy(
            &mut input.by_ref().take(MAX_LIBRARY_SIZE + 1),
            binary.as_file_mut(),
        )?;
        binary.as_file().sync_all()?;
        manifest.verify(binary.path())?;
        let file = format!(
            "{}.{}",
            manifest.sha256.to_ascii_lowercase(),
            std::env::consts::DLL_EXTENSION
        );
        let target = folder.join(&file);
        if target.exists() {
            manifest.verify(&target)?;
        } else {
            binary.persist_noclobber(&target)?;
        }
        manifest.library = file;
        manifest.enabled = true;
        save(&folder, &manifest)?;
        Ok(manifest.id)
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        validate_id(id)?;
        let folder = self.0.join(id);
        let mut manifest = Manifest::open(&folder.join("plugin.json"))?;
        ensure!(manifest.id == id, "插件 ID 与安装目录不匹配");
        manifest.validate()?;
        manifest.enabled = enabled;
        save(&folder, &manifest)
    }

    pub fn entries(&self) -> Vec<PluginEntry> {
        self.manifest_paths()
            .into_iter()
            .filter_map(|path| {
                let manifest = Manifest::open(&path).ok()?;
                if manifest.validate().is_err() {
                    return None;
                }
                Some(PluginEntry {
                    label: format!("{} {} · {}", manifest.name, manifest.version, manifest.id),
                    id: manifest.id,
                    enabled: manifest.enabled,
                })
            })
            .collect()
    }

    pub fn register(&self, registry: &mut DriverRegistry) -> Vec<String> {
        let permits = Arc::new(Semaphore::new(16));
        self.manifest_paths()
            .into_iter()
            .filter_map(|path| {
                let result = (|| {
                    let manifest = Manifest::open(&path)?;
                    manifest.validate()?;
                    let folder = path.parent().context("找不到插件目录")?;
                    ensure!(
                        folder.file_name().and_then(|name| name.to_str()) == Some(&manifest.id),
                        "插件目录与 ID 不匹配"
                    );
                    if manifest.enabled {
                        ensure!(
                            registry.get(&manifest.id).is_err(),
                            "协议驱动 ID 已注册：{}",
                            manifest.id
                        );
                        let library = folder.join(&manifest.library);
                        manifest.verify(&library)?;
                        registry.register(DynamicDriver::load(
                            &library,
                            manifest,
                            permits.clone(),
                        )?)?;
                    }
                    Ok(())
                })();
                result
                    .err()
                    .map(|error: anyhow::Error| format!("{} · {error:#}", path.display()))
            })
            .collect()
    }

    fn manifest_paths(&self) -> Vec<PathBuf> {
        let mut paths: Vec<_> = fs::read_dir(&self.0)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|shape| shape.is_dir()))
            .map(|entry| entry.path().join("plugin.json"))
            .filter(|path| path.is_file())
            .collect();
        paths.sort();
        paths
    }
}

fn save(folder: &Path, manifest: &Manifest) -> Result<()> {
    let temporary = tempfile::NamedTempFile::new_in(folder)?;
    serde_json::to_writer_pretty(temporary.as_file(), manifest)?;
    temporary.as_file().sync_all()?;
    temporary.persist(folder.join("plugin.json"))?;
    Ok(())
}
