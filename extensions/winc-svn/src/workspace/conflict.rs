use super::*;

impl<W: Write + 'static> Workspace<W> {
    fn conflict_info(&mut self, root: &Path, path: &Path) -> Result<xml::Conflict, String> {
        let out = self.run(Some(root), &args(&["info", "--xml"], [svn::target(path)]))?;
        xml::conflict(out.text()?)
    }

    pub(super) fn open_conflict(&mut self, path: &Path) -> Result<(), String> {
        let path = svn::normalize(path);
        let Some(root) = self.owner(&path).map(Path::to_path_buf) else {
            return Ok(());
        };
        let conflict = self.conflict_info(&root, &path)?;
        if let (Some(ours), Some(theirs)) = (&conflict.ours, &conflict.theirs)
            && is_text(&path)
            && is_text(ours)
            && is_text(theirs)
            && conflict.base.as_deref().is_none_or(is_text)
        {
            let response = self.client.call("winc/openMerge", json!({
                "result":path, "ours":ours, "theirs":theirs, "base":conflict.base, "threePane":true
            }))?;
            if let Some(doc) = response["document"].as_u64() {
                self.merges.insert(doc, path);
            }
            return Ok(());
        }
        let title_key = if conflict.tree_action.is_some() {
            "treeConflict"
        } else if conflict.property_conflict && !conflict.text_conflict {
            "propertyConflict"
        } else {
            "merge"
        };
        let title = format!(
            "{} · {}",
            ui::localized_text(self.chinese, title_key),
            ui::name(&path)
        );
        let selected = self.client.pick(
            &title,
            [
                self.tr("Cancel", "取消"),
                self.tr("Use local", "采用本地"),
                self.tr("Use incoming", "采用远端"),
                self.tr("Mark resolved", "标记已解决"),
            ],
        )?;
        if let Some(side @ (1..=3)) = selected {
            self.resolve(&path, side)?;
        }
        Ok(())
    }

    pub(super) fn merge_resolved(&mut self, params: &Value) -> Result<(), String> {
        let Some((doc, path)) = params["document"].as_u64().zip(path(params)) else {
            return Ok(());
        };
        if self.merges.remove(&doc).as_deref() == Some(svn::normalize(&path).as_path()) {
            self.resolve(&path, 3)?;
        }
        Ok(())
    }

    pub(super) fn resolve(&mut self, path: &Path, side: usize) -> Result<(), String> {
        let path = svn::normalize(path);
        let Some(root) = self.owner(&path).map(Path::to_path_buf) else {
            return Ok(());
        };
        let conflict = self.conflict_info(&root, &path)?;
        let target = svn::target(&path);
        if conflict.tree_action.is_some() {
            if side == 2 {
                // Subversion rejects mine-full/theirs-full for tree conflicts. Reverting
                // the victim applies the post-update BASE tree for these update cases.
                let action = conflict.tree_action.as_deref();
                let reason = conflict.tree_reason.as_deref();
                if path == root
                    || !matches!(
                        (action, reason),
                        (Some("delete"), Some("edit")) | (Some("edit"), Some("delete" | "missing"))
                    )
                {
                    return Err(self.tr("Apply the incoming tree change in the working copy, then choose Mark resolved.",
                        "请先在工作副本中应用远端目录结构，再选择「标记已解决」。").into());
                }
                let text = |key| ui::localized_text(self.chinese, key);
                let detail = format!("{}\n\n{}", path.display(), text("confirmTreeImpact"));
                if !self.confirmed(
                    text("confirmRevertTree"),
                    &detail,
                    text("confirmRevert"),
                    true,
                )? {
                    return Ok(());
                }
                self.run(
                    Some(&root),
                    &args(
                        &["revert", "--depth", "infinity", "--remove-added"],
                        [target.clone()],
                    ),
                )?;
            }
            // Working keeps the current tree. A revert may already clear the conflict.
            let status = self.run(
                Some(&root),
                &args(&["status", "--xml", "--depth", "empty"], [target.clone()]),
            )?;
            if xml::status(status.text()?)?
                .iter()
                .any(|change| change.conflict())
            {
                self.run(
                    Some(&root),
                    &args(&["resolve", "--accept", "working"], [target]),
                )?;
            }
        } else {
            let accept = match side {
                1 => "mine-full",
                2 => "theirs-full",
                _ => "working",
            };
            if side != 3 {
                let text = |key| ui::localized_text(self.chinese, key);
                let impact = if side == 1 {
                    text("confirmReplaceLocal")
                } else {
                    text("confirmReplaceIncoming")
                };
                let detail = format!("{}\n\n{impact}", path.display());
                if !self.confirmed(
                    text("confirmReplaceFile"),
                    &detail,
                    text("confirmReplace"),
                    true,
                )? {
                    return Ok(());
                }
            }
            self.run(
                Some(&root),
                &args(&["resolve", "--accept", accept], [target]),
            )?;
        }
        self.refresh(false);
        Ok(())
    }
}

fn is_text(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.len() <= 8 << 20)
        && std::fs::read(path)
            .is_ok_and(|data| !data.contains(&0) && std::str::from_utf8(&data).is_ok())
}
