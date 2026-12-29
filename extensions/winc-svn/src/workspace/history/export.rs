use super::*;
use chrono::{Datelike, Timelike};
use std::io::{Read, Seek};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const DELETED_FILES: &str = "DELETED_FILES.txt";

struct Archive {
    groups: Vec<ArchiveGroup>,
    default_name: String,
}

struct ArchiveGroup {
    entries: Vec<Entry>,
    worktree: Option<String>,
}

impl Archive {
    fn selection<W: Write + 'static>(app: &Workspace<W>) -> Option<Self> {
        let groups: Vec<_> = app
            .selected_revisions()
            .into_values()
            .map(|group| {
                let mut entries: Vec<_> = group.into_iter().cloned().collect();
                entries.sort_by_key(|entry| entry.commit.revision);
                let worktree = app
                    .history_worktree_info(entries.last().unwrap())
                    .and_then(revisions::working_copy_prefix);
                ArchiveGroup { entries, worktree }
            })
            .collect();
        let default_name = match groups.as_slice() {
            [] => return None,
            [group] => {
                let first = group.entries[0].commit.revision;
                let last = group.entries.last().unwrap();
                let name = safe_name(&ui::name(&last.root));
                if first == last.commit.revision {
                    format!("{name}-r{first}.zip")
                } else {
                    format!("{name}-r{first}-r{}.zip", last.commit.revision)
                }
            }
            _ => format!(
                "svn-export-{}revs.zip",
                groups
                    .iter()
                    .map(|group| group.entries.len())
                    .sum::<usize>()
            ),
        };
        Some(Self {
            groups,
            default_name,
        })
    }
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn export_selected_revisions(&mut self) -> Result<(), String> {
        self.require_idle()?;
        let Some(archive) = Archive::selection(self) else {
            return Ok(());
        };
        let title = self.tr("Export changed files as ZIP", "将更改的文件导出为 ZIP");
        let mut params =
            json!({"title":title,"defaultName":archive.default_name,"extensions":["zip"]});
        if let Some(dir) = self
            .preferences
            .export_directory
            .as_ref()
            .filter(|dir| dir.is_dir())
        {
            params["defaultDir"] = json!(dir);
        }
        let chinese = self.chinese;
        self.start_job(
            self.tr("Exporting ZIP", "正在导出 ZIP"),
            move |worker| {
                let result: Result<_, String> = (|| {
                    let reply = worker.prompt("winc/saveFile", params)?;
                    if reply.is_null() {
                        return Ok(None);
                    }
                    let dest = reply
                        .as_str()
                        .map(PathBuf::from)
                        .filter(|path| path.is_absolute() && path.file_name().is_some())
                        .ok_or(if chinese {
                            "请选择有效的 ZIP 文件路径"
                        } else {
                            "Choose a valid ZIP file path"
                        })?;
                    if !dest
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
                    {
                        return Err(if chinese {
                            "请使用 .zip 文件扩展名"
                        } else {
                            "Use the .zip file extension"
                        }
                        .into());
                    }
                    let (files, deleted) = write_archive(worker, &archive, &dest)
                        .map_err(|error| error.to_string())?;
                    Ok(Some((dest, files, deleted)))
                })();
                if worker.cancelled() { Ok(None) } else { result }
            },
            |app, result| {
                let Some((dest, files, deleted)) = result.map_err(|error| {
                    if error == protocol::NO_INTERACTION {
                        error
                    } else if app.chinese {
                        format!("无法导出 ZIP：{error}")
                    } else {
                        format!("Couldn't export ZIP: {error}")
                    }
                })?
                else {
                    return Ok(());
                };
                if let Some(directory) = dest.parent()
                    && let Err(error) = app.preferences.save_export_directory(directory)
                {
                    app.runner.record(error.to_string());
                }
                let message = if app.chinese {
                    format!(
                        "已导出 {files} 个文件，删除清单 {deleted} 项。\n{}",
                        dest.display()
                    )
                } else {
                    let file_unit = if files == 1 { "file" } else { "files" };
                    format!(
                        "Exported {files} {file_unit}, with {deleted} listed as deleted.\n{}",
                        dest.display()
                    )
                };
                app.notice(&message, false);
                Ok(())
            },
        )
    }
}

/// Make a suggested filename or a repository prefix safe across platforms.
fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '-'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches([' ', '.']);
    let trimmed = &trimmed[..trimmed.floor_char_boundary(trimmed.len().min(160))];
    if trimmed.is_empty() {
        "svn".into()
    } else {
        trimmed.into()
    }
}

fn relative_name(path: &str) -> Result<&str, String> {
    let relative = path.strip_prefix('/').unwrap_or(path);
    if relative.split('/').any(|part| {
        part.trim_end_matches([' ', '.']).is_empty()
            || part.contains(['\\', ':'])
            || part.chars().any(char::is_control)
    }) {
        return Err(format!("Invalid repository path: {path:?}"));
    }
    Ok(relative)
}

fn archive_path(repo_prefix: &str, path: &str, worktree: Option<&str>) -> Result<String, String> {
    let relative = relative_name(revisions::display_path(path, worktree))?;
    Ok(format!("{repo_prefix}{relative}"))
}

fn path_collision(name: &str) -> String {
    format!("Conflicting ZIP path: {name}")
}

/// Detect file/directory conflicts and names that collide on common case-insensitive filesystems.
fn validate_archive_files<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<(), String> {
    let mut files = BTreeSet::new();
    for name in names {
        let normalized = name
            .split('/')
            .map(|part| part.trim_end_matches([' ', '.']).to_lowercase())
            .collect::<Vec<_>>()
            .join("/");
        if !files.insert(normalized) {
            return Err(path_collision(name));
        }
    }
    for name in &files {
        if name
            .match_indices('/')
            .any(|(end, _)| files.contains(&name[..end]))
        {
            return Err(path_collision(name));
        }
    }
    Ok(())
}

fn zip_timestamp(date: Option<&str>) -> zip::DateTime {
    // ZIP's DOS timestamp has no time zone and stores seconds in two-second increments.
    let encode = |local: DateTime<Local>| {
        zip::DateTime::from_date_and_time(
            u16::try_from(local.year()).ok()?,
            local.month() as u8,
            local.day() as u8,
            local.hour() as u8,
            local.minute() as u8,
            local.second() as u8,
        )
        .ok()
    };
    date.and_then(|date| DateTime::parse_from_rfc3339(date).ok())
        .and_then(|date| encode(date.with_timezone(&Local)))
        .or_else(|| encode(Local::now()))
        .unwrap_or_default()
}

fn revision_target(entry: &Entry, path: &str, revision: u64) -> String {
    format!("{}@{revision}", svn::url_path(&entry.info.repository, path))
}

fn kind<W>(
    worker: &mut jobs::Worker<W>,
    entry: &Entry,
    change: &xml::LogChange,
) -> Result<xml::PathKind, String> {
    if change.kind != xml::PathKind::Unknown {
        return Ok(change.kind);
    }
    let revision =
        entry.commit.revision - u64::from(change.action == 'D' && entry.commit.revision > 0);
    let output = worker.run(
        Some(&entry.root),
        &args(
            &["info", "--xml", "-r", &revision.to_string()],
            [revision_target(entry, &change.path, revision)],
        ),
    )?;
    let info = xml::info(output.text()?)?;
    Ok(if info.file {
        xml::PathKind::File
    } else {
        xml::PathKind::Directory
    })
}

#[derive(Clone, Copy)]
enum FinalFile<'a> {
    Content(&'a Entry, &'a str),
    Deleted,
}

fn final_files<'a, W>(
    worker: &mut jobs::Worker<W>,
    group: &'a [Entry],
) -> Result<BTreeMap<&'a str, FinalFile<'a>>, String> {
    let mut files = BTreeMap::<&str, FinalFile<'_>>::new();
    for entry in group {
        if worker.cancelled() {
            break;
        }
        let mut changes = Vec::new();
        for change in &entry.commit.changes {
            match kind(worker, entry, change)? {
                xml::PathKind::Directory => {
                    // SVN log often reports just the directory for a recursive deletion.
                    if matches!(change.action, 'D' | 'R') {
                        let dir = change.path.trim_start_matches('/');
                        for (path, file) in &mut files {
                            let path = path.trim_start_matches('/');
                            if dir.is_empty()
                                || path == dir
                                || path
                                    .strip_prefix(dir)
                                    .is_some_and(|tail| tail.starts_with('/'))
                            {
                                *file = FinalFile::Deleted;
                            }
                        }
                    }
                }
                xml::PathKind::File => {
                    let file = if change.action == 'D' {
                        FinalFile::Deleted
                    } else {
                        FinalFile::Content(entry, &change.path)
                    };
                    changes.push((change.path.as_str(), file));
                }
                xml::PathKind::Unknown => unreachable!("the kind was resolved by svn info"),
            }
        }
        files.extend(changes);
    }
    Ok(files)
}

fn copy_revision<W>(
    worker: &mut jobs::Worker<W>,
    entry: &Entry,
    path: &str,
    zip: &mut ZipWriter<&mut std::fs::File>,
    name: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let revision = entry.commit.revision;
    worker.runner.set_cat_output(tempfile::tempfile()?);
    let result = worker.run(
        Some(&entry.root),
        &args(
            &["cat", "--ignore-keywords", "-r", &revision.to_string()],
            [revision_target(entry, path, revision)],
        ),
    );
    let mut contents = worker.runner.take_cat_output();
    result?;
    let large = contents.metadata()?.len() >= u64::from(u32::MAX);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(zip_timestamp(Some(&entry.commit.date)))
        .large_file(large);
    zip.start_file(name, options)?;
    contents.rewind()?;
    let mut buffer = [0; 64 * 1024];
    while !worker.cancelled() {
        let n = contents.read(&mut buffer)?;
        if n == 0 {
            return Ok(());
        }
        zip.write_all(&buffer[..n])?;
    }
    Err("SVN operation cancelled".into())
}

fn write_archive<W>(
    worker: &mut jobs::Worker<W>,
    archive: &Archive,
    dest: &Path,
) -> Result<(usize, usize), Box<dyn std::error::Error>> {
    let mut entries = BTreeMap::new();
    let mut prefixes = BTreeSet::new();
    for group in &archive.groups {
        let prefix = if archive.groups.len() == 1 {
            String::new()
        } else {
            let root = &group.entries.last().unwrap().root;
            let name = safe_name(&ui::name(root));
            let mut unique = name.clone();
            for number in 2.. {
                if prefixes.insert(unique.to_lowercase()) {
                    break;
                }
                unique = format!("{name}-{number}");
            }
            format!("{unique}/")
        };
        // Keep repository paths through the merge and only project the final archive names.
        for (path, file) in final_files(worker, &group.entries)? {
            let name = archive_path(&prefix, path, group.worktree.as_deref())?;
            match entries.entry(name) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(file);
                }
                std::collections::btree_map::Entry::Occupied(slot) => {
                    return Err(path_collision(slot.key()).into());
                }
            }
        }
    }
    let has_deletions = entries
        .values()
        .any(|file| matches!(file, FinalFile::Deleted));
    validate_archive_files(
        entries
            .iter()
            .filter(|(_, file)| matches!(file, FinalFile::Content(..)))
            .map(|(name, _)| name.as_str())
            .chain(has_deletions.then_some(DELETED_FILES)),
    )?;
    let (mut files, mut deleted) = (0, Vec::new());
    let mut temp =
        tempfile::NamedTempFile::new_in(dest.parent().ok_or("The ZIP destination has no parent")?)?;
    let mut zip = ZipWriter::new(temp.as_file_mut());
    for (name, file) in entries {
        if worker.cancelled() {
            return Err("SVN operation cancelled".into());
        }
        match file {
            FinalFile::Content(entry, path) => {
                copy_revision(worker, entry, path, &mut zip, &name)?;
                files += 1;
            }
            FinalFile::Deleted => deleted.push(name),
        }
    }
    if !deleted.is_empty() {
        zip.start_file(
            DELETED_FILES,
            SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .last_modified_time(zip_timestamp(None)),
        )?;
        for path in &deleted {
            writeln!(zip, "{path}")?;
        }
    }
    zip.finish()?.sync_all()?;
    if worker.cancelled() {
        return Err("SVN operation cancelled".into());
    }
    temp.persist(dest)?;
    Ok((files, deleted.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_paths_preserve_utf8_and_reject_unsafe_names() {
        assert_eq!(
            relative_name("/trunk/资料/中文.txt").unwrap(),
            "trunk/资料/中文.txt"
        );
        for path in [
            "//outside",
            "/../escape",
            "/a/.. /escape",
            "/dir\\file",
            "/C:/file",
            "/new\nline",
        ] {
            assert!(relative_name(path).is_err(), "{path:?}");
        }
        assert_eq!(safe_name("a/b"), "a-b");
    }

    #[test]
    fn archive_paths_follow_the_working_copy_prefix_and_detect_collisions() {
        let info = xml::Info {
            repository: "svn://host/hsd".into(),
            url: "svn://host/hsd/ghhy/api".into(),
            uuid: "hsd".into(),
            revision: 493,
            file: false,
        };
        let worktree = revisions::working_copy_prefix(&info);
        let local = "/ghhy/api/app/中文.txt";
        assert_eq!(
            archive_path("", local, worktree.as_deref()).unwrap(),
            "app/中文.txt"
        );
        assert_eq!(
            archive_path("api/", local, worktree.as_deref()).unwrap(),
            "api/app/中文.txt"
        );
        assert_eq!(
            archive_path("", "/ghhy/api-other/app/file", worktree.as_deref()).unwrap(),
            "ghhy/api-other/app/file"
        );
        let outside = archive_path("", "/app/中文.txt", worktree.as_deref()).unwrap();
        let inside = archive_path("", local, worktree.as_deref()).unwrap();
        assert!(validate_archive_files([inside.as_str(), outside.as_str()]).is_err());
        assert!(validate_archive_files(["app", "app/file.txt"]).is_err());
        assert!(validate_archive_files([DELETED_FILES, "deleted_files.txt/child"]).is_err());
        assert!(validate_archive_files(["api/app/中文.txt", "admin/app/中文.txt"]).is_ok());
    }

    #[test]
    fn zip_timestamps_use_revision_time_or_the_current_time() {
        let revision = "2024-03-14T12:24:37.123456Z";
        let stored = zip_timestamp(Some(revision));
        assert_eq!(
            stored.to_string(),
            local_date("2024-03-14T12:24:36Z", "%Y-%m-%d %H:%M:%S")
        );
        for date in [None, Some("not an SVN date")] {
            let stored = zip_timestamp(date);
            assert_ne!(stored, zip::DateTime::default());
            assert!(i32::from(stored.year()).abs_diff(Local::now().year()) <= 1);
        }
    }
}
