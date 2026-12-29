use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

const MAX_BODY: usize = 16 << 20;
pub(crate) const NO_INTERACTION: &str = "\0no-interaction";

pub fn read(input: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        if line.trim().is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':')
            && key.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let length = length
        .filter(|size| *size <= MAX_BODY)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid Content-Length"))?;
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(io::Error::other)
}

pub fn write(output: &mut impl Write, message: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(message)?;
    write!(output, "Content-Length: {}\r\n\r\n", body.len())?;
    output.write_all(&body)?;
    output.flush()
}

pub fn notify(output: &mut impl Write, method: &str, params: Value) -> io::Result<()> {
    write(
        output,
        &json!({"jsonrpc":"2.0", "method":method, "params":params}),
    )
}

pub fn request(output: &mut impl Write, id: u64, method: &str, params: Value) -> io::Result<()> {
    write(
        output,
        &json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}),
    )
}

use std::{
    collections::VecDeque,
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    time::Duration,
};

pub struct Client<W> {
    output: W,
    input: Receiver<Value>,
    pending: VecDeque<Value>,
    id: u64,
}

#[derive(Debug)]
pub struct CallError {
    pub code: Option<i64>,
    pub message: String,
}

impl CallError {
    pub fn is_no_interaction(&self) -> bool {
        // Older hosts may only send a localized message instead of an error code.
        self.code == Some(-32004)
            || (self.code.is_none() && is_no_interaction_message(&self.message))
    }

    pub(crate) fn into_error_string(self) -> String {
        if self.is_no_interaction() {
            NO_INTERACTION.into()
        } else {
            self.message
        }
    }
}

pub(crate) fn is_no_interaction_message(message: &str) -> bool {
    message.contains("is only allowed once within 5 seconds")
        || message.contains("之后的 5 秒内有效，且只能用一次")
}

impl From<String> for CallError {
    fn from(message: String) -> Self {
        Self {
            code: None,
            message,
        }
    }
}

impl From<&str> for CallError {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

pub fn reply(frame: &Value) -> Result<Value, CallError> {
    if let Some(error) = frame.get("error") {
        Err(CallError {
            code: error["code"].as_i64(),
            message: error["message"]
                .as_str()
                .unwrap_or("Host request failed")
                .to_owned(),
        })
    } else {
        Ok(frame["result"].clone())
    }
}

impl<W: Write> Client<W> {
    pub fn new(output: W, input: Receiver<Value>) -> Self {
        Self {
            output,
            input,
            pending: VecDeque::new(),
            id: 0,
        }
    }

    pub fn next(&mut self, timeout: Duration) -> Result<Value, RecvTimeoutError> {
        self.pending
            .pop_front()
            .map_or_else(|| self.input.recv_timeout(timeout), Ok)
    }

    pub fn notify(&mut self, method: &str, params: Value) {
        let _ = notify(&mut self.output, method, params);
    }

    pub fn send(&mut self, method: &str, params: Value) -> io::Result<u64> {
        self.id += 1;
        request(&mut self.output, self.id, method, params)?;
        Ok(self.id)
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.call_with_error(method, params)
            .map_err(CallError::into_error_string)
    }

    pub fn call_with_error(&mut self, method: &str, params: Value) -> Result<Value, CallError> {
        let id = self
            .send(method, params)
            .map_err(|error| error.to_string())?;
        loop {
            let message = self
                .input
                .recv_timeout(Duration::from_secs(300))
                .map_err(|error| error.to_string())?;
            if message["id"] == id {
                return reply(&message);
            }
            if message["method"] == "winc/exit" {
                self.pending.push_front(message);
                return Err("Winc is closing".into());
            }
            if message.get("method").is_some() {
                self.pending.push_back(message);
            }
        }
    }

    pub fn input(
        &mut self,
        title: &str,
        label: &str,
        placeholder: &str,
        value: &str,
    ) -> Result<Option<String>, String> {
        Ok(self.call(
            "winc/showInput",
            input_params(title, label, placeholder, value, false),
        )?["value"]
            .as_str()
            .map(str::to_owned))
    }

    pub fn pick(
        &mut self,
        title: &str,
        options: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<Option<usize>, String> {
        self.pick_with_error(title, options)
            .map_err(CallError::into_error_string)
    }

    pub fn pick_with_error(
        &mut self,
        title: &str,
        options: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<Option<usize>, CallError> {
        let items: Vec<_> = options
            .into_iter()
            .map(|label| json!({"label":label.as_ref()}))
            .collect();
        self.pick_items(title, items)
    }

    pub fn pick_detailed(
        &mut self,
        title: &str,
        options: impl IntoIterator<Item = (impl AsRef<str>, Option<impl AsRef<str>>)>,
    ) -> Result<Option<usize>, String> {
        let items = options
            .into_iter()
            .map(|(label, detail)| match detail {
                Some(detail) => json!({"label":label.as_ref(),"detail":detail.as_ref()}),
                None => json!({"label":label.as_ref()}),
            })
            .collect();
        self.pick_items(title, items)
            .map_err(CallError::into_error_string)
    }

    fn pick_items(&mut self, title: &str, items: Vec<Value>) -> Result<Option<usize>, CallError> {
        let response =
            self.call_with_error("winc/showPick", json!({"title":title,"items":items}))?;
        Ok(response["index"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok()))
    }
}

pub fn input_params(
    title: &str,
    label: &str,
    placeholder: &str,
    value: &str,
    password: bool,
) -> Value {
    json!({
        "title": title,
        "label": label,
        "placeholder": placeholder,
        "value": value,
        "password": password
    })
}

pub fn listen(on_exit: impl Fn() + Send + 'static) -> Receiver<Value> {
    let (sender, input) = mpsc::channel();
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        while let Ok(Some(message)) = read(&mut stdin) {
            let exit = message["method"] == "winc/exit";
            if exit {
                on_exit();
            }
            if sender.send(message).is_err() || exit {
                return;
            }
        }
        on_exit();
    });
    input
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_utf8_byte_count_and_reads_consecutive_frames() {
        let message = json!({"path":"目录/测试.txt"});
        let mut wire = Vec::new();
        write(&mut wire, &message).unwrap();
        write(&mut wire, &message).unwrap();
        let mut wire = wire.as_slice();
        assert_eq!(read(&mut wire).unwrap(), Some(message.clone()));
        assert_eq!(read(&mut wire).unwrap(), Some(message));
        assert_eq!(read(&mut wire).unwrap(), None);
    }
}
