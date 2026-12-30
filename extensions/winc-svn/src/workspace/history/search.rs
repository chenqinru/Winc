use super::*;

const SEARCH_REVISION_SPAN: u64 = 1000;

pub(super) struct SavedLog {
    streams: Vec<Stream>,
    entries: Vec<Entry>,
    selected: BTreeSet<usize>,
    auth_required: bool,
}

impl<W: Write + 'static> Workspace<W> {
    pub(in crate::workspace) fn submit_history_search(
        &mut self,
        value: &str,
    ) -> Result<(), String> {
        let query = value.trim();
        if query.is_empty() {
            return self.input_history_filter(value);
        }
        self.search_history(query.to_owned())
    }

    pub(in crate::workspace) fn input_history_filter(&mut self, value: &str) -> Result<(), String> {
        if value.trim().is_empty()
            && (self.history.remote_search.is_some()
                || self.history.pending_search_selection.is_some())
        {
            return self.restore_saved_log();
        }
        self.history.set_filter(value);
        self.render_history();
        Ok(())
    }

    pub(super) fn clear_history_search(&mut self) -> Result<(), String> {
        if let Some(view) = &self.history_view {
            self.client.notify(
                "winc/setInput",
                json!({"page":view.page.id(),"tab":view.tab,"id":"log-filter","value":""}),
            );
        }
        self.restore_saved_log()
    }

    fn restore_saved_log(&mut self) -> Result<(), String> {
        if self.history.saved_log.is_none() && self.history.remote_search.is_some() {
            self.require_idle()?;
            self.history.remote_search = None;
            self.history.set_filter("");
            return self.load_history(self.history.target.clone());
        }
        let pending = self.history.pending_search_selection.take();
        let loading = self.history_load();
        let paging_search = self.history.remote_search.is_some() && loading == Some(LoadKind::More);
        self.history.filter.clear();
        self.history.remote_search = None;
        self.history.extra = None;
        self.history.clear_revision_diff();
        if let Some(saved) = self.history.saved_log.take() {
            self.history.streams = saved.streams;
            self.history.entries = saved.entries;
            self.history.selected = saved.selected;
            self.history.auth_required = saved.auth_required;
        } else if let Some(selected) = &pending {
            self.history.selected.clone_from(selected);
        } else {
            self.history.ensure_selection();
        }
        if paging_search || pending.is_some() && loading.is_some() {
            self.cancel_job();
        } else {
            self.render_history();
        }
        Ok(())
    }

    pub(super) fn search_history(&mut self, query: String) -> Result<(), String> {
        self.require_idle()?;
        let previous_selection = self.history.selected.clone();
        self.history.clear_revision_diff();
        self.history.set_filter(&query);
        let mut streams: Vec<_> = self
            .history
            .streams
            .iter()
            .map(|stream| {
                Stream::new(
                    stream.root.clone(),
                    stream.scope.clone(),
                    stream.info.clone(),
                )
            })
            .collect();
        let sources = if streams.is_empty() {
            self.history_sources(&self.history.target)
        } else {
            Vec::new()
        };
        let page_size = self.log_page_size;
        self.start_history_job(
            LoadKind::List,
            auth::PromptMode::Interactive,
            move |worker| {
                let error = if streams.is_empty() {
                    let (resolved, error) = history_streams(worker, &sources);
                    streams = resolved;
                    error
                } else {
                    None
                };
                let (entries, search_error) = if let Some(revision) = parse_revision_query(&query) {
                    search_revisions(worker, &mut streams, revision, page_size)
                } else {
                    fetch_search_page(worker, &mut streams, &query, BTreeSet::new(), page_size)
                };
                (
                    !worker.cancelled(),
                    streams,
                    entries,
                    query,
                    search_error.or(error),
                )
            },
            |app, (completed, streams, entries, query, error)| {
                let Some(selected) = app.history.pending_search_selection.take() else {
                    return Ok(());
                };
                if !completed {
                    return Ok(());
                }
                if app.history.remote_search.is_none()
                    && app.history.saved_log.is_none()
                    && app.history.initialized
                {
                    app.history.saved_log = Some(SavedLog {
                        streams: std::mem::take(&mut app.history.streams),
                        entries: std::mem::take(&mut app.history.entries),
                        selected,
                        auth_required: app.history.auth_required,
                    });
                }
                app.history.streams = streams;
                app.history.entries = entries;
                app.history.selected.clear();
                app.history.extra = None;
                app.history.initialized = true;
                app.history.remote_search = Some(query);
                app.history.auth_required = false;
                app.history.ensure_selection();
                error.map_or(Ok(()), Err)
            },
        )?;
        self.history.pending_search_selection = Some(previous_selection);
        Ok(())
    }
}

pub(super) fn parse_revision_query(query: &str) -> Option<u64> {
    let digits = query.trim();
    let digits = digits.strip_prefix(['r', 'R']).unwrap_or(digits);
    if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
        digits.parse().ok().filter(|&revision| revision > 0)
    } else {
        None
    }
}

fn search_revisions<W>(
    worker: &mut jobs::Worker<W>,
    streams: &mut [Stream],
    revision: u64,
    page_size: usize,
) -> (Vec<Entry>, Option<String>) {
    let revision = revision.to_string();
    let tasks: Vec<_> = streams
        .iter()
        .map(|stream| {
            (
                stream.root.as_path(),
                args(
                    &["log", "--xml", "--verbose", "-r", &revision],
                    [stream.log_url(&stream.peg())],
                ),
            )
        })
        .collect();
    let results = worker.run_batch_readonly(&tasks);
    let mut error = None;
    let mut entries = Vec::new();
    for (stream, result) in streams.iter_mut().zip(results) {
        stream.done = true;
        match result.and_then(|output| xml::log(output.text()?)) {
            Ok(log) => entries.extend(log.into_iter().map(|commit| stream.entry(commit))),
            Err(reason)
                if errors::error_codes(&reason)
                    .any(|code| matches!(code, "E160006" | "E195012" | "E160013")) => {}
            Err(reason) => error = Some(reason),
        }
    }
    entries.sort_by(|a, b| {
        (&b.commit.date, b.commit.revision).cmp(&(&a.commit.date, a.commit.revision))
    });
    let mut seen = BTreeSet::new();
    entries.retain(|entry| seen.insert((entry.info.uuid.clone(), entry.commit.revision)));
    entries.truncate(page_size);
    (entries, error)
}

fn next_search_window(upper: u64, span: u64) -> Option<(u64, u64, Option<u64>)> {
    if upper == 0 {
        return None;
    }
    let lower = upper.saturating_sub(span.saturating_sub(1)).max(1);
    Some((upper, lower, (lower > 1).then(|| lower - 1)))
}

fn probe_search_streams<W>(worker: &mut jobs::Worker<W>, streams: &mut [Stream]) -> Option<String> {
    let mut indices = Vec::new();
    let cursors: Vec<_> = streams
        .iter()
        .enumerate()
        .filter(|(_, stream)| !stream.done && stream.end.is_none() && stream.buffered.is_empty())
        .map(|(index, stream)| {
            indices.push(index);
            let peg = stream.peg();
            let range = format!("{peg}:1");
            (
                stream.root.as_path(),
                args(
                    &["log", "--xml", "--quiet", "--limit", "1", "-r", &range],
                    [stream.log_url(&peg)],
                ),
            )
        })
        .collect();
    let results = worker.run_batch_readonly(&cursors);
    let mut error = None;
    for (index, result) in indices.into_iter().zip(results) {
        let stream = &mut streams[index];
        match result.and_then(|output| xml::log(output.text()?)) {
            Ok(log) => {
                stream.end = log
                    .first()
                    .map(|entry| entry.revision)
                    .filter(|&rev| rev > 0);
                stream.done = stream.end.is_none();
            }
            Err(reason) => {
                stream.done = true;
                if !errors::error_codes(&reason)
                    .any(|code| matches!(code, "E160006" | "E195012" | "E160013"))
                {
                    error = Some(reason);
                }
            }
        }
    }
    error
}

fn fill_search_streams<W>(
    worker: &mut jobs::Worker<W>,
    streams: &mut [Stream],
    search: &str,
) -> Option<String> {
    let mut error = None;
    while !worker.cancelled() {
        let mut windows = Vec::new();
        // SVN's --limit caps scanned revisions. Use revision ranges so each
        // request can cover a wide interval even for a small result page.
        let tasks: Vec<_> = streams
            .iter()
            .enumerate()
            .filter(|(_, stream)| !stream.done && stream.buffered.is_empty())
            .filter_map(|(index, stream)| {
                let (upper, lower, next) = next_search_window(stream.end?, SEARCH_REVISION_SPAN)?;
                let range = format!("{upper}:{lower}");
                windows.push((index, next));
                Some((
                    stream.root.as_path(),
                    args(
                        &["log", "--xml", "--verbose", search, "-r", &range],
                        [stream.log_url(&stream.peg())],
                    ),
                ))
            })
            .collect();
        if tasks.is_empty() {
            break;
        }
        let results = worker.run_batch_readonly(&tasks);
        for ((index, next), result) in windows.into_iter().zip(results) {
            let stream = &mut streams[index];
            match result.and_then(|output| xml::log(output.text()?)) {
                Ok(mut log) => {
                    log.sort_by(|a, b| (&b.date, b.revision).cmp(&(&a.date, a.revision)));
                    stream.end = next;
                    stream.done = next.is_none();
                    stream.buffered.extend(log);
                }
                Err(reason)
                    if errors::error_codes(&reason)
                        .any(|code| matches!(code, "E195012" | "E160013")) =>
                {
                    stream.done = true;
                }
                Err(reason) => {
                    stream.done = true;
                    error = Some(reason);
                }
            }
        }
    }
    error
}

pub(super) fn fetch_search_page<W>(
    worker: &mut jobs::Worker<W>,
    streams: &mut [Stream],
    query: &str,
    seen: BTreeSet<(String, u64)>,
    page_size: usize,
) -> (Vec<Entry>, Option<String>) {
    let probe_error = probe_search_streams(worker, streams);
    let search = format!("--search={query}");
    let (entries, error) = merge_log_page(worker, streams, seen, page_size, |worker, streams| {
        fill_search_streams(worker, streams, &search)
    });
    (entries, error.or(probe_error))
}

#[cfg(test)]
mod tests {
    use super::super::tests::node;
    use super::*;

    #[test]
    fn keyword_search_windows_cover_every_revision_once() {
        for (upper, span, expected) in [
            (7512, SEARCH_REVISION_SPAN, Some((7512, 6513, Some(6512)))),
            (512, SEARCH_REVISION_SPAN, Some((512, 1, None))),
            (1000, SEARCH_REVISION_SPAN, Some((1000, 1, None))),
            (999, SEARCH_REVISION_SPAN, Some((999, 1, None))),
            (1, SEARCH_REVISION_SPAN, Some((1, 1, None))),
            (0, SEARCH_REVISION_SPAN, None),
            (42, 1, Some((42, 42, Some(41)))),
            (
                u64::MAX,
                SEARCH_REVISION_SPAN,
                Some((u64::MAX, u64::MAX - 999, Some(u64::MAX - 1000))),
            ),
        ] {
            assert_eq!(next_search_window(upper, span), expected);
        }

        let mut next = Some(7512);
        let mut ranges = Vec::new();
        while let Some(upper) = next {
            let (upper, lower, following) =
                next_search_window(upper, SEARCH_REVISION_SPAN).unwrap();
            ranges.push((lower..=upper).rev());
            next = following;
        }
        assert_eq!(ranges.len(), 8);
        assert!(ranges.into_iter().flatten().eq((1..=7512).rev()));
    }

    #[test]
    fn revision_queries_accept_only_positive_decimal_revisions() {
        for (query, revision) in [
            ("11", Some(11)),
            (" r11 \t", Some(11)),
            ("R0011", Some(11)),
            ("18446744073709551615", Some(u64::MAX)),
            ("18446744073709551616", None),
            ("0", None),
            ("r0", None),
            ("r", None),
            ("", None),
            (" ", None),
            ("+1", None),
            ("-1", None),
            ("r+1", None),
            ("1.0", None),
            ("r 1", None),
            ("r1:r2", None),
            ("１２", None),
            ("fix r1", None),
        ] {
            assert_eq!(parse_revision_query(query), revision, "{query:?}");
        }
    }

    #[test]
    fn history_search_links_and_footer_are_localized() {
        let (_, input) = std::sync::mpsc::channel();
        let mut app = Workspace::new(Client::new(Vec::new(), input));
        for (chinese, search, go, count, more, back) in [
            (
                false,
                "Search repository",
                "Go to r11",
                "1 found · ",
                "Load more",
                "Back to log",
            ),
            (
                true,
                "在仓库中搜索",
                "查找 r11",
                "找到 1 条 · ",
                "加载更多",
                "返回全部日志",
            ),
        ] {
            app.chinese = chinese;
            app.history.remote_search = None;
            app.history.entries.clear();
            app.history.streams.clear();
            for (query, label) in [("old-file", search), (" R011 ", go)] {
                app.history.set_filter(query);
                let nodes = app.history_nodes(Page::Dock, Size::default());
                let link = &node(&nodes, "log-empty-state")["children"][1]["children"][0];
                assert_eq!(link["id"], "log-remote-search");
                assert_eq!(link["muted"], true);
                assert_eq!(
                    link["spans"],
                    json!([{"text":label,"link":"log-search-remote"}])
                );
            }
            app.history.remote_search = Some("R011".into());
            let nodes = app.history_nodes(Page::Dock, Size::default());
            assert_eq!(nodes.len(), 2);
            let footer = &node(&nodes, "log-empty-state")["children"][1];
            assert_eq!(footer["center"], true);
            assert_eq!(footer["children"][0]["id"], "log-search-footer");
            assert_eq!(
                footer["children"][0]["spans"],
                json!([{"text":back,"link":"log-clear-search"}])
            );

            let root = PathBuf::from("/workspace/copy");
            app.history.entries.push(Entry {
                root: root.clone(),
                scope: root,
                info: xml::Info {
                    url: "file:///repo".into(),
                    repository: "file:///repo".into(),
                    uuid: "test".into(),
                    revision: 11,
                    file: false,
                },
                commit: xml::LogEntry {
                    revision: 11,
                    author: String::new(),
                    date: String::new(),
                    message: "result".into(),
                    changes: Vec::new(),
                },
            });
            let nodes = app.history_nodes(Page::Dock, Size::default());
            assert!(nodes.iter().all(|node| node["id"] != "log-search-banner"));
            let footer = &node(&nodes, "log-list")["children"][1];
            assert_eq!(footer["center"], true);
            assert_eq!(footer["children"][0]["id"], "log-search-footer");
            assert_eq!(
                footer["children"][0]["spans"],
                json!([count, {"text":back,"link":"log-clear-search"}])
            );

            app.history.remote_search = Some("result".into());
            app.history.set_filter("result");
            let entry = &app.history.entries[0];
            app.history.streams.push(Stream::new(
                entry.root.clone(),
                entry.scope.clone(),
                entry.info.clone(),
            ));
            let nodes = app.history_nodes(Page::Dock, Size::default());
            let footer = &node(&nodes, "log-list")["children"][1];
            assert_eq!(
                footer["children"][0]["spans"],
                json!([
                    count, {"text":more,"link":"log-more"}, " · ", {"text":back,"link":"log-clear-search"}
                ])
            );
        }
    }
}
