//! The sidebar: the usual folders, bookmarks and mounted drives.

use std::path::{Path, PathBuf};

pub struct Place {
    pub label: String,
    pub path: PathBuf,
}

/// Headed groups, leaving out empty ones.
pub type Sections = Vec<(&'static str, Vec<Place>)>;

const FOLDERS: [&str; 6] = [
    "Desktop",
    "Downloads",
    "Documents",
    "Pictures",
    "Music",
    "Videos",
];

pub fn load(home: &Path) -> Sections {
    let read = |p: PathBuf| std::fs::read_to_string(p).unwrap_or_default();
    let mut places = vec![Place {
        label: "Home".into(),
        path: home.to_path_buf(),
    }];
    places.extend(
        FOLDERS
            .iter()
            .map(|name| Place {
                label: (*name).into(),
                path: home.join(name),
            })
            .filter(|p| p.path.is_dir()),
    );
    let mut pinned = bookmarks(&read(home.join(".config/gtk-3.0/bookmarks")));
    // Desktops often bookmark the standard folders, which are listed already.
    pinned.retain(|pin| places.iter().all(|p| p.path != pin.path));
    let trash = crate::undo::trash_folder(home);
    if trash.is_dir() {
        places.push(Place {
            label: "Trash".into(),
            path: trash,
        });
    }
    let drives = drives(&read("/proc/self/mounts".into()));
    [("Places", places), ("Pinned", pinned), ("Drives", drives)]
        .into_iter()
        .filter(|(_, places)| !places.is_empty())
        .collect()
}

/// Decodes `%20` and the `\040` of the mount table.
fn unescape(text: &str, mark: u8, digits: usize, radix: u32) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let code = (bytes[i] == mark)
            .then(|| text.get(i + 1..i + 1 + digits))
            .flatten()
            .and_then(|d| u8::from_str_radix(d, radix).ok());
        match code {
            Some(byte) => {
                out.push(byte);
                i += 1 + digits;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// GTK's bookmark file: `file:///path optional label` per line.
fn bookmarks(file: &str) -> Vec<Place> {
    file.lines()
        .filter_map(|line| {
            let (uri, label) = line.split_once(' ').unwrap_or((line, ""));
            let path = PathBuf::from(unescape(uri.strip_prefix("file://")?, b'%', 2, 16));
            let label = match label {
                "" => path.file_name()?.to_string_lossy().into_owned(),
                label => label.to_owned(),
            };
            Some(Place { label, path })
        })
        .collect()
}

/// Filesystems on block devices, once each, without boot partitions and images.
fn drives(mounts: &str) -> Vec<Place> {
    let mut seen = Vec::new();
    mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');
            let (device, at) = (fields.next()?, unescape(fields.next()?, b'\\', 3, 8));
            if !device.starts_with("/dev/") || device.starts_with("/dev/loop") {
                return None;
            }
            if at.starts_with("/boot") || at.starts_with("/efi") || seen.contains(&device) {
                return None;
            }
            seen.push(device);
            let path = PathBuf::from(at);
            let label = path.file_name().map_or_else(
                || "File system".into(),
                |n| n.to_string_lossy().into_owned(),
            );
            Some(Place { label, path })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_each_real_drive_once() {
        let mounts = "proc /proc proc rw 0 0\n\
            /dev/sda2 / ext4 rw 0 0\n\
            /dev/sda1 /boot vfat rw 0 0\n\
            /dev/sdb1 /run/media/me/My\\040Disk ext4 rw 0 0\n\
            /dev/sda2 /var/lib/bind ext4 rw 0 0\n\
            /dev/loop0 /snap/x squashfs ro 0 0\n";
        let labels: Vec<_> = drives(mounts).into_iter().map(|p| p.label).collect();
        assert_eq!(labels, ["File system", "My Disk"]);
    }

    #[test]
    fn reads_bookmarks_with_and_without_labels() {
        let found = bookmarks("file:///tmp/a%20b\nfile:///srv/x Work stuff\nsftp://host/ y\n");
        let pairs: Vec<_> = found
            .iter()
            .map(|p| (p.label.as_str(), p.path.to_str()))
            .collect();
        assert_eq!(
            pairs,
            [("a b", Some("/tmp/a b")), ("Work stuff", Some("/srv/x"))]
        );
    }
}
