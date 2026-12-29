use super::*;

enum Destination {
    Default,
    Named(String),
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn changelist_action(
        &mut self,
        action: &str,
        root: &Path,
        source: Option<&str>,
        paths: Vec<PathBuf>,
    ) -> Result<(), String> {
        let (paths, destination) = match (action, source) {
            ("rename-changelist", Some(source)) => {
                let Some(name) = self.prompt_changelist_name(Some(source))? else {
                    return Ok(());
                };
                let mut lists = self.native_changelists(root)?;
                if lists.contains_key(&name) {
                    return Err(ui::localized_text(self.chinese, "changelistNameExists").into());
                }
                (
                    lists.remove(source).unwrap_or_default(),
                    Destination::Named(name),
                )
            }
            ("delete-changelist", Some(source)) => (
                self.native_changelists(root)?
                    .remove(source)
                    .unwrap_or_default(),
                Destination::Default,
            ),
            ("changelist" | "changelist-group" | "unchangelist", _) => {
                let paths = self.changelist_files(root, paths)?;
                if paths.is_empty() {
                    self.notice(
                        ui::localized_text(self.chinese, "changelistsOnlySupportFiles"),
                        false,
                    );
                    return Ok(());
                }
                if action == "unchangelist" {
                    if source.is_none() {
                        return Ok(());
                    }
                    (paths, Destination::Default)
                } else if let Some(destination) = self.pick_changelist(root, source)? {
                    (paths, destination)
                } else {
                    return Ok(());
                }
            }
            _ => return Ok(()),
        };
        if paths.is_empty() {
            return Ok(());
        }

        let mut options = vec!["changelist", "--depth", "empty"];
        if let Some(source) = source {
            options.extend(["--changelist", source]);
        }
        let targets = paths.iter().map(|path| svn::target(path));
        let command = match destination {
            Destination::Default => {
                options.push("--remove");
                args(&options, targets)
            }
            Destination::Named(name) => args(&options, std::iter::once(name).chain(targets)),
        };
        self.run_group_command(
            ui::localized_text(self.chinese, "updatingChangelists"),
            root.to_path_buf(),
            command,
        )
    }

    fn changelist_names(&self, root: &Path) -> BTreeSet<String> {
        self.repositories
            .get(root)
            .into_iter()
            .flat_map(|repo| repo.changes.values())
            .filter(|change| self.owner(&change.path) == Some(root))
            .filter_map(|change| change.changelist.clone())
            .collect()
    }

    fn native_changelists(
        &mut self,
        root: &Path,
    ) -> Result<BTreeMap<String, Vec<PathBuf>>, String> {
        // Normal files with a changelist are omitted from the sidebar's change rows.
        let command = args(
            &["status", "--xml", "--ignore-externals"],
            [svn::target(root)],
        );
        let output = self.run(Some(root), &command)?;
        let mut lists = xml::changelists(output.text()?)?;
        lists.retain(|_, paths| {
            for path in paths.iter_mut() {
                if !path.is_absolute() {
                    *path = root.join(&*path);
                }
            }
            paths.retain(|path| self.owner(path) == Some(root));
            !paths.is_empty()
        });
        Ok(lists)
    }

    fn pick_changelist(
        &mut self,
        root: &Path,
        source: Option<&str>,
    ) -> Result<Option<Destination>, String> {
        // Reserve space for the new list and, when needed, the default group in the host picker.
        const MAX_ITEMS: usize = 1000;
        let mut names = self.changelist_names(root);
        names.extend(self.native_changelists(root)?.into_keys());
        let destinations: Vec<_> = source
            .map(|_| Destination::Default)
            .into_iter()
            .chain(
                names
                    .into_iter()
                    .filter(|name| Some(name.as_str()) != source)
                    .take(MAX_ITEMS - 1 - usize::from(source.is_some()))
                    .map(Destination::Named),
            )
            .collect();

        if !destinations.is_empty() {
            let text = |key| ui::localized_text(self.chinese, key);
            let labels = destinations
                .iter()
                .map(|destination| match destination {
                    Destination::Default => text("defaultChangelist"),
                    Destination::Named(name) => name.as_str(),
                })
                .chain(std::iter::once(text("newChangelistMenu")));
            let Some(index) = self.client.pick(text("chooseChangelist"), labels)? else {
                return Ok(None);
            };
            if index != destinations.len() {
                return Ok(destinations.into_iter().nth(index));
            }
        }

        Ok(self
            .prompt_changelist_name(None)?
            .filter(|name| Some(name.as_str()) != source)
            .map(Destination::Named))
    }

    fn prompt_changelist_name(&mut self, current: Option<&str>) -> Result<Option<String>, String> {
        let text = |key| ui::localized_text(self.chinese, key);
        let title = text(if current.is_some() {
            "renameChangelist"
        } else {
            "newChangelist"
        });
        let Some(value) = self.client.input(
            title,
            text("changelistName"),
            text("changelistNamePlaceholder"),
            current.unwrap_or_default(),
        )?
        else {
            return Ok(None);
        };
        let name = value.trim();
        if current == Some(value.as_str()) || current == Some(name) {
            return Ok(None);
        }
        if name.is_empty()
            || value.chars().any(char::is_control)
            || value.contains(['\u{2028}', '\u{2029}'])
        {
            return Err(text("changelistInvalidName").into());
        }
        if name.starts_with('-') {
            return Err(text("changelistNameStartsWithHyphen").into());
        }
        Ok(Some(name.to_owned()))
    }

    fn changelist_files(
        &mut self,
        root: &Path,
        paths: Vec<PathBuf>,
    ) -> Result<Vec<PathBuf>, String> {
        let mut files = Vec::new();
        let mut missing = Vec::new();
        for path in paths {
            match path.symlink_metadata() {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => files.push(path),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => missing.push(path),
                Err(error) => return Err(error.to_string()),
            }
        }
        if !missing.is_empty() {
            // Scheduled deletions have no filesystem entry. SVN info still distinguishes files from directories.
            let command = args(
                &["info", "--xml", "--depth", "empty"],
                missing.iter().map(|path| svn::target(path)),
            );
            let output = self.run(Some(root), &command)?;
            files.extend(
                xml::info_file_paths(output.text()?)?
                    .into_iter()
                    .map(|path| root.join(path)),
            );
        }
        Ok(files)
    }
}
