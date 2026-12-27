use super::{ui::name, *};

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn ignore_path(&mut self, root: &Path, path: &Path) -> Result<(), String> {
        let Some(parent) = path.parent() else {
            return Ok(());
        };
        let name = name(path);
        if name.contains(['\n', '\r']) {
            return Err(self
                .tr(
                    "This name cannot be written to svn:ignore",
                    "该名称无法写入 svn:ignore",
                )
                .into());
        }
        let mut rules = self.ignore_rules(root, parent)?;
        let pattern: String = name
            .chars()
            .flat_map(|ch| {
                let escape = matches!(ch, '[' | ']' | '?' | '*' | '\\');
                [escape.then_some('\\'), Some(ch)].into_iter().flatten()
            })
            .collect();
        if !rules.contains(&pattern) {
            rules.push(pattern);
            self.write_ignore(root, parent, &rules)?;
        }
        Ok(())
    }

    pub(super) fn edit_ignore(&mut self, root: &Path) -> Result<(), String> {
        const FIRST_RULE: usize = 3;
        let original = self.ignore_rules(root, root)?;
        let mut rules = original.clone();
        let title = format!(
            "{} · {}",
            self.tr("Edit ignore rules", "编辑忽略规则"),
            name(root)
        );
        loop {
            let mut options = vec![
                self.tr("Cancel", "取消").to_owned(),
                self.tr("Add rule…", "添加规则…").to_owned(),
                self.tr("Save rules", "保存规则").to_owned(),
            ];
            options.extend(
                rules
                    .iter()
                    .take(1000 - FIRST_RULE)
                    .map(|rule| format!("{}  {rule}", self.tr("Remove rule", "删除规则"))),
            );
            match self.client.pick(&title, options)? {
                Some(1) => {
                    if let Some(rule) = self.client.input(
                        self.tr("Add ignore rule", "添加忽略规则"),
                        self.tr("Ignore rule", "忽略规则"),
                        self.tr("e.g. *.log or build", "例如 *.log 或 build"),
                        "",
                    )? {
                        if rule.trim().is_empty() || rule.contains(['\r', '\n', '\0']) {
                            self.notice(
                                self.tr(
                                    "Enter a non-empty, single-line ignore rule",
                                    "请输入一条非空的单行忽略规则",
                                ),
                                true,
                            );
                        } else if !rules.contains(&rule) {
                            rules.push(rule);
                        }
                    }
                }
                Some(2) => {
                    if rules != original {
                        // Avoid overwriting rules changed externally while the dialog was open.
                        if self.ignore_rules(root, root)? != original {
                            return Err(self
                                .tr(
                                    "The ignore rules changed while this dialog was open. Reopen it to try again.",
                                    "编辑期间忽略规则已被修改。请重新打开此窗口后再试。",
                                )
                                .into());
                        }
                        self.write_ignore(root, root, &rules)?;
                    }
                    return Ok(());
                }
                Some(index) if index >= FIRST_RULE && index - FIRST_RULE < rules.len() => {
                    rules.remove(index - FIRST_RULE);
                }
                _ => return Ok(()),
            }
        }
    }

    fn ignore_rules(&mut self, root: &Path, path: &Path) -> Result<Vec<String>, String> {
        let command = args(&["propget", "--xml", "svn:ignore"], [svn::target(path)]);
        let output = self.runner.run(Some(root), &command, &Auth::default());
        if !output.success && output.stderr.contains("W200017") {
            return Ok(Vec::new());
        }
        let doc = xml::parse(output.text()?)?;
        let rules = doc
            .descendants()
            .find(|node| node.has_tag_name("property"))
            .and_then(|node| node.text())
            .unwrap_or_default();
        Ok(rules.lines().map(str::to_owned).collect())
    }

    fn write_ignore(&mut self, root: &Path, path: &Path, rules: &[String]) -> Result<(), String> {
        let value = if rules.is_empty() {
            String::new()
        } else {
            format!("{}\n", rules.join("\n"))
        };
        // Keep rule text out of command arguments and avoid option parsing on pattern prefixes.
        let mut file = tempfile::NamedTempFile::new().map_err(|error| error.to_string())?;
        file.write_all(value.as_bytes())
            .map_err(|error| error.to_string())?;
        let command = args(
            &[
                "propset",
                "--file",
                &file.path().to_string_lossy(),
                "svn:ignore",
            ],
            [svn::target(path)],
        );
        self.run(Some(root), &command)?;
        self.refresh(false);
        Ok(())
    }
}
