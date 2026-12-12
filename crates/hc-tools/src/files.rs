use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Component, Path};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rustix::fd::OwnedFd;
use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;
use tokio::sync::watch;

use crate::{MAX_DEPTH, MAX_FILE, MAX_PATH, ensure_live};

const MAX_ENTRIES: usize = 4096;
const MAX_MATCHES: usize = 64;
const MAX_SEARCH_BYTES: usize = 8 * 1024 * 1024;
const TEMP_PREFIX: &str = ".hc-write-";
const PATH_DENIED: &str = "путь не ведёт к обычному файлу под рабочим корнем";
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn dir_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

fn blocked_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        ".git"
            | ".ssh"
            | ".gnupg"
            | ".aws"
            | ".azure"
            | ".kube"
            | ".docker"
            | ".config"
            | ".npmrc"
            | ".pypirc"
            | ".netrc"
            | ".git-credentials"
            | ".gitconfig"
            | ".pgpass"
            | ".htpasswd"
            | ".bash_history"
            | ".zsh_history"
            | "credentials"
            | "secrets"
            | "id_rsa"
            | "id_dsa"
            | "id_ecdsa"
            | "id_ed25519"
            | "..namedfork"
    ) || name.starts_with(".env")
        || name.starts_with("credentials.")
        || name.starts_with("secrets.")
        || name.starts_with(TEMP_PREFIX)
        || [".key", ".pem", ".p12", ".pfx", ".kdbx", ".jks", ".keystore"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

fn safe_component(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name
            .chars()
            .any(|c| c.is_control() || c == '\\' || c == ':')
        && !blocked_name(name)
}

pub(crate) fn path(path: &str) -> Result<&str, String> {
    if path.len() > MAX_PATH
        || path.split('/').count() > MAX_DEPTH
        || !path.split('/').all(safe_component)
    {
        return Err("нужен относительный путь без '..', ссылок и защищённых имён".into());
    }
    Ok(path)
}

#[derive(Clone)]
pub(crate) struct Root {
    fd: Arc<OwnedFd>,
    stat: Stat,
}

impl Root {
    pub(crate) fn open(root: &Path) -> Result<Self, String> {
        // Путь конфигурации доверенный: разрешаем системные псевдонимы вроде /var на macOS.
        let error = "не удалось открыть рабочий корень";
        let root = root.canonicalize().map_err(|_| error)?;
        let mut fd = fs::open("/", dir_flags(), Mode::empty()).map_err(|_| error)?;
        for part in root.components() {
            match part {
                Component::RootDir => {}
                Component::Normal(name) => {
                    fd = fs::openat(&fd, name, dir_flags(), Mode::empty()).map_err(|_| error)?;
                }
                _ => return Err(error.into()),
            }
        }
        let stat = fs::fstat(&fd).map_err(|_| error)?;
        Ok(Self {
            fd: Arc::new(fd),
            stat,
        })
    }

    pub(crate) fn chdir(&self) -> io::Result<()> {
        unsafe extern "C" {
            fn fchdir(fd: std::ffi::c_int) -> std::ffi::c_int;
        }
        // SAFETY: fd жив до возврата; fchdir async-signal-safe после fork.
        if unsafe { fchdir(self.fd.as_raw_fd()) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn parent<'a>(&self, path: &'a str) -> Result<(OwnedFd, &'a str), String> {
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        let mut fd = self.directory(&self.fd, ".").map_err(|_| PATH_DENIED)?;
        for part in parent.split('/').filter(|part| !part.is_empty()) {
            fd = self.directory(&fd, part).map_err(|_| PATH_DENIED)?;
        }
        Ok((fd, name))
    }

    fn directory(&self, parent: &OwnedFd, name: &str) -> rustix::io::Result<OwnedFd> {
        let fd = fs::openat(parent, name, dir_flags(), Mode::empty())?;
        if fs::fstat(&fd)?.st_dev != self.stat.st_dev {
            return Err(Errno::XDEV);
        }
        Ok(fd)
    }

    fn regular(&self, stat: &Stat) -> bool {
        FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
            && stat.st_dev == self.stat.st_dev
            && stat.st_nlink == 1
    }

    fn stat_file(&self, parent: &OwnedFd, name: &str, new: bool) -> Result<Option<Stat>, String> {
        match fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) if self.regular(&stat) => Ok(Some(stat)),
            Err(Errno::NOENT) if new => Ok(None),
            _ => Err(PATH_DENIED.into()),
        }
    }

    pub(crate) fn check(&self, path: &str, write: bool) -> Result<(), String> {
        let (parent, name) = self.parent(path)?;
        self.stat_file(&parent, name, write).map(|_| ())
    }

    fn open_read(&self, parent: &OwnedFd, name: &str) -> Result<std::fs::File, String> {
        let before = self.stat_file(parent, name, false)?.ok_or(PATH_DENIED)?;
        let flags =
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
        let fd = fs::openat(parent, name, flags, Mode::empty()).map_err(|_| PATH_DENIED)?;
        let stat = fs::fstat(&fd).map_err(|_| PATH_DENIED)?;
        if !self.regular(&stat) || before.st_ino != stat.st_ino {
            return Err(PATH_DENIED.into());
        }
        if stat.st_size > MAX_FILE as i64 {
            return Err("превышен размер файла".into());
        }
        Ok(fd.into())
    }

    pub(crate) fn read(
        &self,
        path: &str,
        cancel: &watch::Receiver<bool>,
    ) -> Result<String, String> {
        let (parent, name) = self.parent(path)?;
        let mut file = self.open_read(&parent, name)?;
        read_text(&mut file, MAX_FILE + 1, cancel)?
            .ok_or_else(|| "превышен размер файла или файл не в UTF-8".into())
    }

    pub(crate) fn write(
        &self,
        path: &str,
        content: &str,
        cancel: &watch::Receiver<bool>,
    ) -> Result<String, String> {
        let (parent, name) = self.parent(path)?;
        let before = self.stat_file(&parent, name, true)?;
        ensure_live(cancel)?;
        let (mut temp, mut file) = Temp::create(&parent)?;
        for chunk in content.as_bytes().chunks(8192) {
            ensure_live(cancel)?;
            file.write_all(chunk)
                .map_err(|_| "не удалось записать файл")?;
        }
        let current = self.stat_file(&parent, name, true)?;
        if before.as_ref().map(|stat| stat.st_ino) != current.as_ref().map(|stat| stat.st_ino) {
            return Err("цель записи изменилась".into());
        }
        if let Some(stat) = current {
            // Сохраняем обычные права файла, но не setuid/setgid.
            let mode = Mode::from_bits_truncate(stat.st_mode & 0o777);
            fs::fchmod(&file, mode).map_err(|_| "не удалось сохранить права файла")?;
        }
        ensure_live(cancel)?;
        let install_error = "не удалось установить записанный файл";
        if before.is_none() {
            // Создание не перезаписывает появившийся параллельно файл.
            fs::linkat(&parent, &temp.name, &parent, name, AtFlags::empty())
                .map_err(|_| install_error)?;
        } else {
            // Замена имени не меняет прежний inode, даже при гонке с созданием hard link.
            fs::renameat(&parent, &temp.name, &parent, name).map_err(|_| install_error)?;
            temp.unlink_on_drop = false;
        }
        Ok("файл записан".into())
    }

    pub(crate) fn search(
        &self,
        query: &str,
        cancel: &watch::Receiver<bool>,
    ) -> Result<String, String> {
        let mut search = Search {
            query,
            cancel,
            deadline: Instant::now() + Duration::from_secs(2),
            remaining_entries: MAX_ENTRIES,
            remaining_bytes: MAX_SEARCH_BYTES,
            matches: Vec::new(),
        };
        let start = self
            .directory(&self.fd, ".")
            .map_err(|_| "не удалось открыть рабочий каталог для поиска")?;
        search.walk(self, &start, "", 1)?;
        ensure_live(cancel)?;
        search.matches.sort_unstable();
        serde_json::to_string(&search.matches).map_err(|_| "не удалось вернуть пути".into())
    }
}

// При ошибке, отмене или установке через linkat временное имя удаляется до возврата.
struct Temp<'a> {
    parent: &'a OwnedFd,
    name: String,
    unlink_on_drop: bool,
}

impl<'a> Temp<'a> {
    fn create(parent: &'a OwnedFd) -> Result<(Self, std::fs::File), String> {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        for _ in 0..16 {
            let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let name = format!("{TEMP_PREFIX}{}-{id}", std::process::id());
            match fs::openat(parent, &name, flags, Mode::RUSR | Mode::WUSR) {
                Ok(fd) => {
                    return Ok((
                        Self {
                            parent,
                            name,
                            unlink_on_drop: true,
                        },
                        fd.into(),
                    ));
                }
                Err(Errno::EXIST) => continue,
                Err(_) => break,
            }
        }
        Err("не удалось создать временный файл".into())
    }
}

impl Drop for Temp<'_> {
    fn drop(&mut self) {
        if self.unlink_on_drop {
            let _ = fs::unlinkat(self.parent, &self.name, AtFlags::empty());
        }
    }
}

fn read_text(
    file: &mut std::fs::File,
    limit: usize,
    cancel: &watch::Receiver<bool>,
) -> Result<Option<String>, String> {
    let mut buffer = [0; 8192];
    let mut data = Vec::new();
    let mut reader = file.take(limit as u64);
    loop {
        ensure_live(cancel)?;
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => data.extend_from_slice(&buffer[..n]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("не удалось прочесть файл".into()),
        }
    }
    ensure_live(cancel)?;
    if data.len() == limit {
        return Ok(None);
    }
    Ok(String::from_utf8(data).ok())
}

struct Search<'a> {
    query: &'a str,
    cancel: &'a watch::Receiver<bool>,
    deadline: Instant,
    remaining_entries: usize,
    remaining_bytes: usize,
    matches: Vec<String>,
}

impl Search<'_> {
    fn walk(
        &mut self,
        root: &Root,
        fd: &OwnedFd,
        prefix: &str,
        depth: usize,
    ) -> Result<(), String> {
        let mut dir = Dir::read_from(fd).map_err(|_| "не удалось открыть каталог поиска")?;
        loop {
            ensure_live(self.cancel)?;
            if self.remaining_entries == 0
                || self.matches.len() == MAX_MATCHES
                || Instant::now() >= self.deadline
            {
                break;
            }
            let Some(entry) = dir.read() else {
                break;
            };
            let entry = entry.map_err(|_| "не удалось прочесть каталог поиска")?;
            self.remaining_entries -= 1;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            if !safe_component(name) || prefix.len() + name.len() > MAX_PATH {
                continue;
            }
            let Ok(stat) = fs::statat(fd, name, AtFlags::SYMLINK_NOFOLLOW) else {
                continue;
            };
            let path = format!("{prefix}{name}");
            if FileType::from_raw_mode(stat.st_mode) == FileType::Directory && depth < MAX_DEPTH {
                if let Ok(child) = root.directory(fd, name) {
                    self.walk(root, &child, &format!("{path}/"), depth + 1)?;
                }
            } else if root.regular(&stat)
                && (path.contains(self.query) || self.matches_text(root, fd, name)?)
            {
                self.matches.push(path);
            }
        }
        Ok(())
    }

    fn matches_text(&mut self, root: &Root, fd: &OwnedFd, name: &str) -> Result<bool, String> {
        // Резервируем максимум на файл, чтобы рост файла не обходил суммарный бюджет.
        if self.remaining_bytes <= MAX_FILE {
            return Ok(false);
        }
        let Ok(mut file) = root.open_read(fd, name) else {
            return Ok(false);
        };
        self.remaining_bytes -= MAX_FILE + 1;
        match read_text(&mut file, MAX_FILE + 1, self.cancel) {
            Ok(Some(text)) => {
                self.remaining_bytes += MAX_FILE + 1 - text.len().max(1);
                Ok(text.contains(self.query))
            }
            _ => {
                ensure_live(self.cancel)?;
                Ok(false)
            }
        }
    }
}
