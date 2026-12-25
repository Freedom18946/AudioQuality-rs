use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::{Builder, TempDir};

pub const WORKSPACE_NAME: &str = ".audio-quality";
const OWNER_MARKER: &str = "AudioQuality-rs workspace v1\n";

pub struct InputDirectory<'a> {
    path: &'a Path,
    #[cfg(unix)]
    directory: File,
}

impl<'a> InputDirectory<'a> {
    pub fn open(path: &'a Path) -> io::Result<Self> {
        Ok(Self {
            path,
            #[cfg(unix)]
            directory: {
                use std::os::unix::fs::OpenOptionsExt;
                OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                    .open(path)?
            },
        })
    }

    #[cfg(unix)]
    pub fn open_file(&self, path: &Path) -> io::Result<File> {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::os::unix::ffi::OsStrExt;
        use std::path::Component;

        let relative = path.strip_prefix(self.path).map_err(io::Error::other)?;
        let mut components = relative.components().peekable();
        let mut parent = None::<File>;
        while let Some(component) = components.next() {
            let Component::Normal(name) = component else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "音频路径超出扫描目录",
                ));
            };
            let name = CString::new(name.as_bytes())?;
            let is_directory = components.peek().is_some();
            let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
            if is_directory {
                flags |= libc::O_DIRECTORY;
            }
            let directory = parent.as_ref().unwrap_or(&self.directory);
            // openat resolves one component below the directory held by an open descriptor.
            let descriptor = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
            if descriptor < 0 {
                return Err(io::Error::last_os_error());
            }
            // A successful openat returned a descriptor owned by this process.
            let file = unsafe { File::from_raw_fd(descriptor) };
            if is_directory {
                parent = Some(file);
            } else if file.metadata()?.is_file() {
                return Ok(file);
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "路径不是普通文件",
                ));
            }
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "未提供音频文件路径",
        ))
    }

    #[cfg(not(unix))]
    pub fn open_file(&self, path: &Path) -> io::Result<File> {
        if !path.starts_with(self.path) || path.canonicalize()? != path {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "无法验证音频路径",
            ));
        }
        open_regular(path, false)
    }
}

pub fn file_uri(path: &Path) -> String {
    use std::fmt::Write as _;
    #[cfg(windows)]
    let normalized = {
        let value = path.to_string_lossy().replace('\\', "/");
        if let Some(unc) = value.strip_prefix("//?/UNC/") {
            format!("//{unc}")
        } else {
            value.strip_prefix("//?/").unwrap_or(&value).to_owned()
        }
    };
    #[cfg(windows)]
    let (prefix, bytes) = if let Some(unc) = normalized.strip_prefix("//") {
        ("file://", unc.as_bytes())
    } else {
        ("file:///", normalized.as_bytes())
    };
    #[cfg(not(windows))]
    let (prefix, bytes) = ("file://", path.as_os_str().as_encoded_bytes());
    let mut uri = String::from(prefix);
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || b"-._~/:".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

pub struct ScanWorkspace {
    path: PathBuf,
    _lock: File,
}

impl ScanWorkspace {
    pub fn open(base: &Path) -> Result<Self> {
        let path = base.join(WORKSPACE_NAME);
        let marker = path.join("owner.lock");
        let mut directory = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        match directory.create(&path) {
            Ok(()) => {
                let mut file = Builder::new().tempfile_in(&path)?;
                file.write_all(OWNER_MARKER.as_bytes())?;
                file.as_file().sync_all()?;
                file.persist_noclobber(&marker)?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                anyhow::ensure!(
                    fs::symlink_metadata(&path)?.is_dir(),
                    "输出目录不是普通目录: {}",
                    path.display()
                );
            }
            Err(error) => return Err(error.into()),
        }

        let start = Instant::now();
        let file = loop {
            match open_regular(&marker, true) {
                Ok(file) => break file,
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        && start.elapsed() < Duration::from_millis(250) =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("无法确认输出目录归属: {}", path.display()))
                }
            }
        };
        let mut contents = String::new();
        (&file).take(128).read_to_string(&mut contents)?;
        anyhow::ensure!(
            contents == OWNER_MARKER,
            "输出目录归属不匹配: {}",
            path.display()
        );
        file.lock().context("无法锁定扫描工作区")?;
        Ok(Self { path, _lock: file })
    }

    pub fn cache_path(&self) -> PathBuf {
        self.path.join("cache.json")
    }

    pub fn begin_report(&self) -> Result<TempDir> {
        Builder::new()
            .prefix("scan-")
            .tempdir_in(&self.path)
            .context("无法创建报告批次")
    }

    pub fn publish(
        &self,
        report: TempDir,
        manifest: impl FnOnce(&str) -> serde_json::Value,
    ) -> Result<PathBuf> {
        #[cfg(unix)]
        File::open(report.path())?.sync_all()?;
        let name = report
            .path()
            .file_name()
            .and_then(|part| part.to_str())
            .context("报告批次名无效")?;
        atomic_json(&self.path.join("latest.json"), true, &manifest(name))?;
        let path = report.keep();
        #[cfg(unix)]
        File::open(&self.path)?.sync_all()?;
        Ok(path)
    }
}

pub fn open_regular(path: &Path, write: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "路径不是普通文件",
        ));
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "路径不是普通文件",
        ));
    }
    Ok(file)
}

pub fn atomic_json(path: &Path, safe_mode: bool, value: &impl Serialize) -> Result<()> {
    atomic_write(path, safe_mode, |output| {
        serde_json::to_writer_pretty(output, value).context("序列化 JSON 失败")
    })
}

/// 原子写入文件，避免符号链接跟随导致的外部文件覆盖风险。
pub fn atomic_write(
    path: &Path,
    safe_mode: bool,
    write: impl FnOnce(&mut BufWriter<&mut fs::File>) -> Result<()>,
) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("输出路径缺少父目录: {}", path.display()))?;

    if safe_mode {
        reject_symlink(path)?;
    }

    let mut tmp = Builder::new()
        .prefix(".audio_quality_tmp_")
        .tempfile_in(parent)
        .with_context(|| format!("无法在目录中创建临时文件: {}", parent.display()))?;

    {
        let mut writer = BufWriter::new(tmp.as_file_mut());
        write(&mut writer).with_context(|| format!("写入临时文件失败: {}", path.display()))?;
        writer
            .flush()
            .with_context(|| format!("刷新临时文件失败: {}", path.display()))?;
    }
    tmp.as_file()
        .sync_all()
        .with_context(|| format!("同步临时文件失败: {}", path.display()))?;

    if safe_mode {
        reject_symlink(path)?;
    }

    tmp.persist(path)
        .map_err(|e| anyhow!(e.error))
        .with_context(|| format!("原子写入失败: {}", path.display()))?;

    Ok(())
}

/// 原子写入字符串。
#[cfg(test)]
pub fn atomic_write_string(path: &Path, content: &str, safe_mode: bool) -> Result<()> {
    atomic_write(path, safe_mode, |writer| {
        Ok(writer.write_all(content.as_bytes())?)
    })
}

fn reject_symlink(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(anyhow!(
            "检测到符号链接输出路径，已拒绝写入: {}",
            path.display()
        )),
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(_) => Err(anyhow!("输出路径不是普通文件: {}", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("无法检查输出路径: {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_atomic_write_string_basic() {
        let dir = TempDir::new().expect("tempdir");
        let output = dir.path().join("out.txt");
        atomic_write_string(&output, "hello", true).expect("write failed");
        let content = std::fs::read_to_string(&output).expect("read failed");
        assert_eq!(content, "hello");
    }

    #[cfg(unix)]
    #[test]
    fn test_atomic_write_reject_symlink() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().expect("tempdir");
        let target = dir.path().join("target.txt");
        std::fs::write(&target, "old").expect("write old");

        let link = dir.path().join("out.txt");
        symlink(&target, &link).expect("symlink");

        let err = atomic_write_string(&link, "new", true).expect_err("should reject symlink");
        assert!(err.to_string().contains("符号链接"));
        let content = std::fs::read_to_string(&target).expect("read target");
        assert_eq!(content, "old");
    }

    #[test]
    fn failed_publication_drops_unpublished_batch() {
        let root = TempDir::new().unwrap();
        let workspace = ScanWorkspace::open(root.path()).unwrap();
        let batch = workspace.begin_report().unwrap();
        let batch_path = batch.path().to_owned();
        fs::create_dir(workspace.path.join("latest.json")).unwrap();
        assert!(workspace
            .publish(batch, |name| serde_json::json!({ "directory": name }))
            .is_err());
        assert!(!batch_path.exists());
    }
}
