use super::*;
use std::io::{Read, Seek};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const DELETED_FILES: &str = "DELETED_FILES.txt";

struct Archive {
    groups: Vec<Vec<Entry>>,
    default_name: String,
}

impl Archive {
    fn selection<W: Write + 'static>(app: &Workspace<W>) -> Option<Self> {
        let groups: Vec<Vec<Entry>> = app
            .selected_revisions()
            .into_values()
            .map(|group| {
                let mut entries: Vec<_> = group.into_iter().cloned().collect();
                entries.sort_by_key(|entry| entry.commit.revision);
                entries
            })
            .collect();
        let default_name = match groups.as_slice() {
            [] => return None,
            [group] => {
                let first = group[0].commit.revision;
                let last = group.last().unwrap();
                let name = safe_name(&ui::name(&last.root));
                if first == last.commit.revision {
                    format!("{name}-r{first}.zip")
                } else {
                    format!("{name}-r{first}-r{}.zip", last.commit.revision)
                }
            }
            _ => format!(
                "svn-export-{}revs.zip",
                groups.iter().map(Vec::len).sum::<usize>()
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
                    if app.chinese {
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
                            if dir.is_empty()
                                || *path == dir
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
                    changes.push((relative_name(&change.path)?, file));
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
            let root = &group.last().unwrap().root;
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
        entries.extend(
            final_files(worker, group)?
                .into_iter()
                .map(|(path, file)| (format!("{prefix}{path}"), file)),
        );
    }
    if matches!(entries.get(DELETED_FILES), Some(FinalFile::Content(..)))
        && entries
            .values()
            .any(|entry| matches!(entry, FinalFile::Deleted))
    {
        return Err("DELETED_FILES.txt is already a file in the selected revisions".into());
    }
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
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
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
}
