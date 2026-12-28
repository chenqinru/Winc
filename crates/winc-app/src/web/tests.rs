//! `web` 的测试：请求地址、响应上限与错误信息脱敏。

use super::*;

#[test]
fn credentials_in_addresses_are_hidden() {
    assert_eq!(
        redact("curl: (5) bad proxy http://u:p@proxy.corp:8080/ and https://a@b"),
        "curl: (5) bad proxy http://proxy.corp:8080/ and https://b"
    );
    assert_eq!(redact("mail me at a@b.c"), "mail me at a@b.c");
    assert_eq!(
        redact("see https://winc.si/x?a=b@c"),
        "see https://winc.si/x?a=b@c"
    );
    assert_eq!(
        Failure::from_curl(Some(3), "curl: (3) http://u:p@x", false),
        Failure::Other("curl: (3) http://x".to_owned())
    );
}

#[test]
fn curl_requests_addresses_literally() {
    let curl = curl();
    assert!(curl.get_args().any(|arg| arg == "--globoff"));
}

#[test]
fn release_feed_and_download_follow_two_redirects() {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::time::Duration;

    if !command("curl")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
    {
        return;
    }
    let entry = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let assets = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let origin = format!("http://{}", entry.local_addr().unwrap());
    let storage = format!("http://{}", assets.local_addr().unwrap());
    let serve = |listener: &TcpListener, path: &str, response: &str| {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut request = BufReader::new(&mut socket);
        let mut line = String::new();
        request.read_line(&mut line).unwrap();
        assert!(line.starts_with(&format!("GET {path} ")), "{line:?}");
        loop {
            line.clear();
            if request.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                break;
            }
        }
        socket.write_all(response.as_bytes()).unwrap();
    };
    let server = std::thread::spawn(move || {
        for (name, body) in [
            ("appcast-linux.xml", "<rss/>"),
            ("Winc.AppImage", "package"),
        ] {
            let release = format!("/releases/download/v0.4.0-svn.3/{name}");
            serve(
                &entry,
                &format!("/releases/latest/download/{name}"),
                &format!(
                    "HTTP/1.1 302 Found\r\nLocation: {release}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                ),
            );
            serve(
                &entry,
                &release,
                &format!(
                    "HTTP/1.1 302 Found\r\nLocation: {storage}/{name}?signed=1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                ),
            );
            serve(
                &assets,
                &format!("/{name}?signed=1"),
                &format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ),
            );
        }
    });

    assert_eq!(
        fetch(
            &format!("{origin}/releases/latest/download/appcast-linux.xml"),
            5,
            None
        ),
        Ok(b"<rss/>".to_vec())
    );
    let download = curl_request(&[], 5, None)
        .args([
            "--output",
            "-",
            &format!("{origin}/releases/latest/download/Winc.AppImage"),
        ])
        .output()
        .unwrap();
    assert!(download.status.success(), "{:?}", download.stderr);
    assert_eq!(download.stdout, b"package");
    server.join().unwrap();
}

#[cfg(unix)]
#[test]
fn bounded_download_drains_diagnostics_and_stops_at_overflow() {
    let (send, recv) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut cmd = command("sh");
        cmd.args(["-c", "head -c 262144 /dev/zero >&2; printf 123456789"]);
        let _ = send.send(bounded_output(&mut cmd, 4));
    });
    let output = recv
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap()
        .unwrap();
    // 多读一个字节让调用方区分恰好达到上限与超限。
    assert_eq!(output.stdout, b"12345");
    assert!(output.stderr.len() <= 16 * 1024);
}
