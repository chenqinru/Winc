mod discovery;
mod preferences;
mod protocol;
mod svn;
mod workspace;

use std::{io, sync::mpsc::RecvTimeoutError, time::Duration};

fn main() {
    let input = protocol::listen(svn::runner::cancel);
    let mut app = workspace::Workspace::new(protocol::Client::new(io::stdout().lock(), input));
    loop {
        match app.client.next(Duration::from_millis(45)) {
            Ok(event) if event["method"] == "winc/exit" => break,
            Ok(event) => {
                app.event(event);
                app.tick();
            }
            Err(RecvTimeoutError::Timeout) => app.tick(),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    app.shutdown();
}
