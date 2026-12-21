//! A local HTTP server that answers with recorded responses, for the tracker clients' tests, so no
//! test reaches a real tracker. The recordings are hand-trimmed mock data in tests/fixtures.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc;

/// A request the server answered.
pub struct Request {
    /// Like `GET /rest/api/3/issue/ENG-52?fields=... HTTP/1.1`.
    pub line: String,
    headers: Vec<(String, String)>,
    pub body: String,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or_default()
    }
}

pub struct Server {
    /// Where it listens, like `http://127.0.0.1:41234`.
    pub url: String,
    got: mpsc::Receiver<Request>,
}

impl Server {
    /// The requests answered so far, in order.
    pub fn requests(&self) -> Vec<Request> {
        self.got.try_iter().collect()
    }
}

/// The status that answers nothing: the connection closes once the request is read, as a dropped
/// one does.
pub const DROP: u16 = 0;

/// The status that never answers: the connection stays open and silent for a minute, as a
/// tracker's does when it's overloaded or a proxy stalls.
pub const HANG: u16 = 1;

/// The status that answers 401 and says, as Jira does, that a CAPTCHA must be solved first.
pub const CAPTCHA: u16 = 2;

/// Answers one connection per response, in order, each with that status and JSON body (`DROP` or
/// `HANG` for none). A request is recorded before it's answered, so once the client has its answer,
/// `requests` has it.
pub fn serve(responses: Vec<(u16, &'static str)>) -> Server {
    serve_answers(responses.into_iter().map(|(status, body)| Answer::new(status, body)).collect())
}

/// One recorded answer: a status (or `DROP`, `HANG`, `CAPTCHA`), the headers to add to the usual
/// ones (a `Content-Type` replaces the usual JSON one), and the body. `DROP` and `HANG` send
/// nothing, so they take no headers.
pub struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
    after: std::time::Duration,
}

impl Answer {
    pub fn new(status: u16, body: impl Into<String>) -> Self {
        Self { status, headers: Vec::new(), body: body.into(), after: std::time::Duration::ZERO }
    }

    /// Sent only this long after its request, as a read a service holds is.
    pub fn after(mut self, held: std::time::Duration) -> Self {
        self.after = held;
        self
    }

    /// With header `name: value` too, such as `Retry-After` or `ETag`. Refuses what would make the
    /// answer malformed by mistake: a line break, or a second length, connection or transfer
    /// encoding.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        assert!(self.status != DROP && self.status != HANG, "{name}: DROP and HANG send nothing");
        assert!(!format!("{name}{value}").contains(['\r', '\n']), "a line break in {name}");
        let fixed = ["content-length", "connection", "transfer-encoding"];
        assert!(!fixed.contains(&name.to_ascii_lowercase().as_str()), "{name} is set already");
        self.headers.push((name.to_string(), value.to_string()));
        self
    }
}

/// `serve`, for answers that need headers of their own.
pub fn serve_answers(answers: Vec<Answer>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, got) = mpsc::channel();
    std::thread::spawn(move || {
        for Answer { status, headers, body, after } in answers {
            let Ok((stream, _)) = listener.accept() else { return };
            let mut reader = BufReader::new(stream);
            let Some(request) = read_request(&mut reader) else { return };
            let _ = tx.send(request);
            std::thread::sleep(after);
            if status == DROP {
                continue;
            }
            let mut stream = reader.into_inner();
            if status == HANG {
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(60));
                    drop(stream);
                });
                continue;
            }
            let typed = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
            let mut extra =
                if typed { "" } else { "Content-Type: application/json\r\n" }.to_string();
            extra.extend(headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")));
            let status = match status {
                CAPTCHA => {
                    extra.push_str("X-Authentication-Denied-Reason: CAPTCHA_CHALLENGE\r\n");
                    401
                }
                status => status,
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status} Recorded\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n\
                 {body}",
                body.len()
            );
        }
    });
    Server { url, got }
}

/// A URL where nothing listens, so a request to it is refused.
pub fn closed() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

fn read_request(reader: &mut impl BufRead) -> Option<Request> {
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h).ok()?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        let (k, v) = h.split_once(':')?;
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    let request = Request { line: line.trim_end().to_string(), headers, body: String::new() };
    let len = request.header("content-length").and_then(|n| n.parse().ok()).unwrap_or(0);
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    Some(Request { body: String::from_utf8_lossy(&body).into_owned(), ..request })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_with_the_headers_given() {
        let server = serve_answers(vec![
            Answer::new(429, r#"{"code": "rate_limited"}"#).header("Retry-After", "7"),
            Answer::new(304, "").header("ETag", "\"3\""),
            Answer::new(502, "<html>Bad gateway</html>").header("content-type", "text/html"),
        ]);
        let agent: ureq::Agent = crate::net::config(crate::net::TRACKER_TIMEOUT)
            .http_status_as_error(false)
            .build()
            .into();
        let r = agent.get(&format!("{}/a", server.url)).call().unwrap();
        assert_eq!(r.status(), 429);
        assert_eq!(r.headers().get("retry-after").unwrap(), "7");
        assert_eq!(r.into_body().read_to_string().unwrap(), r#"{"code": "rate_limited"}"#);
        let r = agent.get(&format!("{}/b", server.url)).call().unwrap();
        assert_eq!(r.status(), 304);
        assert_eq!(r.headers().get("etag").unwrap(), "\"3\"");
        let r = agent.get(&format!("{}/c", server.url)).call().unwrap();
        let types: Vec<_> = r.headers().get_all("content-type").iter().collect();
        assert_eq!(types, ["text/html"]);
        let lines: Vec<String> = server.requests().into_iter().map(|r| r.line).collect();
        assert_eq!(lines, ["GET /a HTTP/1.1", "GET /b HTTP/1.1", "GET /c HTTP/1.1"]);
    }

    #[test]
    #[should_panic(expected = "a line break")]
    fn refuses_a_line_break_in_a_header() {
        let _ = Answer::new(200, "").header("ETag", "\"3\"\r\nX-Injected: 1");
    }

    #[test]
    #[should_panic(expected = "is set already")]
    fn refuses_a_second_length() {
        let _ = Answer::new(200, "").header("Content-Length", "9");
    }

    #[test]
    #[should_panic(expected = "is set already")]
    fn refuses_a_transfer_encoding() {
        let _ = Answer::new(200, "").header("Transfer-Encoding", "chunked");
    }

    #[test]
    #[should_panic(expected = "send nothing")]
    fn refuses_headers_on_an_answer_never_sent() {
        let _ = Answer::new(HANG, "").header("Retry-After", "1");
    }
}
