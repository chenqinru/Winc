//! 将已生成冲突标记的结果文件接入本机原生合并界面。

use super::messages::{Reason, Request, optional_bool};
use super::place::{FileRef, file_fields, read_file_ref};
use super::*;
use winc_editor::DocumentId;

const METHOD: &str = "winc/openMerge";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OpenMerge {
    result: FileRef,
    ours: FileRef,
    theirs: FileRef,
    base: Option<FileRef>,
    three_pane: bool,
}

pub(super) fn read(params: &Json) -> Result<Request, Reason> {
    let file = |field| {
        let value = params.get(field).ok_or(Reason::BadParams {
            method: METHOD,
            field,
        })?;
        if let Some(path) = value.as_str() {
            return read_file_ref(
                &Json::object([("path", Json::String(path.into()))]),
                METHOD,
                Some(field),
            );
        }
        read_file_ref(value, METHOD, Some(field))
    };
    Ok(Request::OpenMerge(OpenMerge {
        result: file("result")?,
        ours: file("ours")?,
        theirs: file("theirs")?,
        base: match params.get("base") {
            None | Some(Json::Null) => None,
            Some(_) => Some(file("base")?),
        },
        three_pane: optional_bool(params, METHOD, "threePane")?.unwrap_or(false),
    }))
}

impl App {
    pub(super) fn code_open_merge(
        &mut self,
        plugin: &str,
        merge: OpenMerge,
        received: Instant,
        receipt: &workspace::Receipt,
    ) -> Result<Json, (i32, String)> {
        // External merge reads its inputs asynchronously. All-file grants cover the source
        // snapshots, including temporary files outside the workspace.
        if self.code_file_root(plugin)?.is_some() {
            return Err(host::denied());
        }
        self.code_require_interaction(plugin, METHOD, received)?;
        let reach = |file: &FileRef| {
            if !matches!(file, FileRef::Local(_)) {
                return Err(host::denied());
            }
            self.code_reach(file)
                .map_err(|error| (host::UNREACHABLE, error.text()))
        };
        let result = reach(&merge.result)?;
        let sides = [reach(&merge.ours)?, reach(&merge.theirs)?];
        let base = merge.base.as_ref().map(reach).transpose()?;
        if sides.contains(&result) || base.as_ref() == Some(&result) || !self.may_be_file(&result) {
            return Err((messages::INVALID_PARAMS, METHOD.to_owned()));
        }
        let bound = receipt.bind(Some(&result))?;
        let generation = self
            .plugins
            .as_ref()
            .and_then(|p| p.code.running.get(plugin))
            .ok_or_else(host::lost)?
            .generation;
        let owner = (plugin.to_owned(), generation);
        self.open_text_path(&result);
        let doc = self
            .editor
            .active()
            .filter(|doc| doc.path.as_deref() == Some(&self.editor.document_path(&result)))
            .ok_or_else(host::lost)?
            .id;
        self.when_loaded(move |app| {
            if bound.valid()
                && app
                    .plugins
                    .as_ref()
                    .and_then(|p| p.code.running.get(&owner.0))
                    .is_some_and(|process| process.generation == generation && process.running())
            {
                app.open_plugin_merge(doc, result, sides, owner, merge.three_pane);
            }
        });
        Ok(Json::object([("document", Json::Number(doc.0 as f64))]))
    }

    pub(in crate::app) fn code_merge_resolved(
        &mut self,
        plugin: &str,
        generation: u64,
        doc: DocumentId,
        path: &Path,
    ) {
        let current = self
            .plugins
            .as_ref()
            .and_then(|p| p.code.running.get(plugin));
        if current.is_some_and(|process| process.generation == generation && process.running()) {
            let (path, remote) = file_fields(Some(path));
            self.code_send(
                plugin,
                "winc/mergeResolved",
                Json::object([
                    ("path", path),
                    ("remote", remote),
                    ("document", Json::Number(doc.0 as f64)),
                ]),
            );
        }
    }
}

#[cfg(test)]
#[test]
fn open_merge_requires_two_sides_and_accepts_an_optional_base() {
    let params = Json::parse(r#"{"result":{"path":"/wc/f"},"ours":"/wc/f.mine","theirs":"/wc/f.r2","base":"/wc/f.r1","threePane":true}"#).unwrap();
    assert!(matches!(
        read(&params),
        Ok(Request::OpenMerge(OpenMerge {
            base: Some(_),
            three_pane: true,
            ..
        }))
    ));
    let incomplete = Json::parse(r#"{"result":"/wc/f","ours":"/wc/f.mine"}"#).unwrap();
    assert!(read(&incomplete).is_err());
}
