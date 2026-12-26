//! `http.request`: one HTTP call with a size-capped response.

use std::time::{Duration, Instant};

use das_core::{
    ConfigField, Node, NodeCategory, NodeContext, NodeError, NodeMeta, NodeOutput, async_trait,
};
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, Url, redirect};
use serde_json::{Map, Value, json};

pub struct HttpRequest;

struct Request {
    method: Method,
    url: Url,
    headers: HeaderMap,
    body: Option<Vec<u8>>,
    timeout: Duration,
    follow_redirects: bool,
    max_bytes: usize,
}

struct Response {
    status: u16,
    reason: String,
    url: String,
    headers: Map<String, Value>,
    body: Vec<u8>,
    truncated: bool,
    duration_ms: u64,
}

fn pairs(value: &Value) -> impl Iterator<Item = (&str, &str)> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, value)| (key.as_str(), value.as_str().unwrap_or_default()))
}

/// `application/x-www-form-urlencoded` encoding of key/value pairs.
fn form_encode(fields: &Value) -> String {
    let mut scratch = Url::parse("http://localhost/").expect("static URL parses");
    scratch.query_pairs_mut().extend_pairs(pairs(fields));
    scratch.query().unwrap_or_default().to_owned()
}

/// Describes a transport failure without the noise of nested error types.
fn describe(err: &reqwest::Error, timeout: Duration) -> String {
    if err.is_timeout() {
        return format!("timed out after {} s", timeout.as_secs_f64());
    }
    let mut message = if err.is_connect() {
        "could not connect".to_owned()
    } else if err.is_redirect() {
        "too many redirects".to_owned()
    } else {
        "request failed".to_owned()
    };
    // The innermost cause is the useful part ("connection refused", "certificate has expired").
    let mut source = std::error::Error::source(err);
    let mut cause = None;
    while let Some(inner) = source {
        cause = Some(inner.to_string());
        source = inner.source();
    }
    if let Some(cause) = cause {
        message.push_str(": ");
        message.push_str(&cause);
    }
    message
}

async fn send(request: Request) -> Result<Response, String> {
    // TLS uses rustls with the ring provider and the operating system's certificate store.
    // rustls marks ring as deprecated because it lacks post-quantum key exchange; it is kept
    // because the alternative (aws-lc-rs) adds a C build and well over a megabyte to the binary.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let started = Instant::now();
    let timeout = request.timeout;
    let client = reqwest::Client::builder()
        .user_agent(concat!(
            "DesktopAutomationStudio/",
            env!("CARGO_PKG_VERSION")
        ))
        .timeout(timeout)
        .redirect(if request.follow_redirects {
            redirect::Policy::limited(10)
        } else {
            redirect::Policy::none()
        })
        .build()
        .map_err(|err| format!("cannot set up the HTTP client: {err}"))?;
    let mut builder = client
        .request(request.method, request.url)
        .headers(request.headers);
    if let Some(body) = request.body {
        builder = builder.body(body);
    }
    let mut response = builder
        .send()
        .await
        .map_err(|err| describe(&err, timeout))?;

    let status = response.status();
    let mut headers = Map::new();
    for (name, value) in response.headers() {
        let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
        match headers.get_mut(name.as_str()) {
            // Repeated headers (Set-Cookie) are joined, as HTTP allows.
            Some(Value::String(existing)) => {
                existing.push_str(", ");
                existing.push_str(&value);
            }
            _ => {
                headers.insert(name.as_str().to_owned(), Value::String(value));
            }
        }
    }
    let url = response.url().to_string();
    let mut body = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| describe(&err, timeout))?
    {
        let room = request.max_bytes - body.len();
        if chunk.len() > room {
            body.extend_from_slice(&chunk[..room]);
            truncated = true;
            // Stop downloading: dropping the response closes the connection.
            break;
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Response {
        status: status.as_u16(),
        reason: status.canonical_reason().unwrap_or_default().to_owned(),
        url,
        headers,
        body,
        truncated,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

/// The bytes of a JSON body. The editor stores JSON it cannot parse yet (because it contains a
/// template such as `{ "n": {{ input.count }} }`) as text, and it is still text after rendering.
/// That text is the JSON document itself, so it is parsed and sent as it is rather than encoded
/// a second time as a JSON string.
fn json_body(value: &Value) -> Result<Vec<u8>, NodeError> {
    let Some(source) = value.as_str() else {
        return Ok(serde_json::to_vec(value)?);
    };
    let parsed: Value = serde_json::from_str(source)
        .map_err(|err| NodeError::new(format!("JSON body is not valid JSON: {err}")))?;
    Ok(serde_json::to_vec(&parsed)?)
}

fn build_request(ctx: &NodeContext<'_>) -> Result<Request, NodeError> {
    let raw_url = ctx.str("url")?.trim();
    let mut url = Url::parse(raw_url)
        .map_err(|err| NodeError::new(format!("URL: `{raw_url}` is not valid: {err}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(NodeError::new(format!(
            "URL: only http and https are supported, got `{}`",
            url.scheme()
        )));
    }
    if pairs(ctx.get("query")).next().is_some() {
        url.query_pairs_mut().extend_pairs(pairs(ctx.get("query")));
    }
    let method = ctx.get("method").as_str().unwrap_or("GET");
    let method = Method::from_bytes(method.as_bytes())
        .map_err(|_| NodeError::new(format!("Method: `{method}` is not an HTTP method")))?;

    let mut headers = HeaderMap::new();
    for (name, value) in pairs(ctx.get("headers")) {
        let name = HeaderName::from_bytes(name.trim().as_bytes())
            .map_err(|_| NodeError::new(format!("Headers: `{name}` is not a valid header name")))?;
        let value = HeaderValue::from_str(value)
            .map_err(|_| NodeError::new(format!("Headers: the value of `{name}` is not valid")))?;
        headers.insert(name, value);
    }
    let (body, content_type) = match ctx.get("body_type").as_str() {
        Some("json") => (
            Some(json_body(ctx.get("body_json"))?),
            Some("application/json"),
        ),
        Some("text") => (
            Some(
                ctx.get("body_text")
                    .as_str()
                    .unwrap_or_default()
                    .as_bytes()
                    .to_vec(),
            ),
            Some("text/plain; charset=utf-8"),
        ),
        Some("form") => (
            Some(form_encode(ctx.get("body_form")).into_bytes()),
            Some("application/x-www-form-urlencoded"),
        ),
        _ => (None, None),
    };
    if let Some(content_type) = content_type
        && !headers.contains_key(CONTENT_TYPE)
    {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    }
    let seconds = ctx
        .get("timeout")
        .as_f64()
        .unwrap_or(30.0)
        .clamp(0.1, 3600.0);
    let kilobytes = ctx
        .get("max_response_kb")
        .as_u64()
        .unwrap_or(1024)
        .clamp(1, 16_384);
    Ok(Request {
        method,
        url,
        headers,
        body,
        timeout: Duration::from_secs_f64(seconds),
        follow_redirects: ctx.get("follow_redirects").as_bool().unwrap_or(true),
        max_bytes: usize::try_from(kilobytes).unwrap_or(1024) * 1024,
    })
}

#[async_trait]
impl Node for HttpRequest {
    fn meta(&self) -> NodeMeta {
        let body_is = |kind: &str| [json!(kind)];
        NodeMeta::new("http.request", "HTTP request", NodeCategory::Network)
            .description("Calls a web address or API and returns the status, headers and body.")
            .icon("globe")
            .field(
                ConfigField::select(
                    "method",
                    "Method",
                    &[
                        ("GET", "GET"),
                        ("POST", "POST"),
                        ("PUT", "PUT"),
                        ("PATCH", "PATCH"),
                        ("DELETE", "DELETE"),
                        ("HEAD", "HEAD"),
                    ],
                )
                .default("GET"),
            )
            .field(
                ConfigField::text("url", "URL")
                    .required()
                    .placeholder("https://api.example.com/items"),
            )
            .field(
                ConfigField::key_value("query", "Query parameters")
                    .description("Added to the URL, correctly encoded."),
            )
            .field(ConfigField::key_value("headers", "Headers"))
            .field(
                ConfigField::select(
                    "body_type",
                    "Body",
                    &[
                        ("none", "None"),
                        ("json", "JSON"),
                        ("text", "Text"),
                        ("form", "Form (URL-encoded)"),
                    ],
                )
                .default("none"),
            )
            .field(
                ConfigField::json("body_json", "JSON body")
                    .placeholder("{ \"name\": \"{{ input.name }}\" }")
                    .show_when("body_type", &body_is("json")),
            )
            .field(ConfigField::multiline("body_text", "Text body").show_when("body_type", &body_is("text")))
            .field(ConfigField::key_value("body_form", "Form fields").show_when("body_type", &body_is("form")))
            .field(
                ConfigField::number("timeout", "Timeout (seconds)")
                    .default(30)
                    .range(Some(0.1), Some(3600.0)),
            )
            .field(ConfigField::boolean("follow_redirects", "Follow redirects").default(true))
            .field(
                ConfigField::boolean("fail_on_error", "Fail on an error status")
                    .default(true)
                    .description("Fails the step when the status is not 2xx. Turn off to inspect `status` yourself."),
            )
            .field(
                ConfigField::boolean("fail_on_unreachable", "Fail when the server cannot be reached")
                    .default(true)
                    .description(
                        "Fails the step when there is no answer at all: unknown host, refused connection, timeout. \
                         Turn off to continue with `ok` false, `status` 0 and the reason in `error`.",
                    ),
            )
            .field(
                ConfigField::number("max_response_kb", "Response limit (KB)")
                    .default(1024)
                    .integer()
                    .range(Some(1.0), Some(16_384.0))
                    .description("A longer body is cut and `truncated` is set."),
            )
            .output_field("status", "number", "HTTP status code, e.g. 200. 0 when the server could not be reached.")
            .output_field("ok", "boolean", "True for a 2xx status.")
            .output_field("headers", "object", "Response headers, names in lowercase.")
            .output_field("body", "string", "Response body as text (cut at the response limit).")
            .output_field("json", "any", "The body parsed as JSON, or null when it is not JSON.")
            .output_field("size", "number", "Bytes of body that were read.")
            .output_field("truncated", "boolean", "True when the body was longer than the limit.")
            .output_field("url", "string", "The final URL, after redirects.")
            .output_field("duration_ms", "number", "How long the request took.")
            .output_field(
                "error",
                "string",
                "Why the server could not be reached; empty when it answered.",
            )
    }

    async fn execute(&self, ctx: &mut NodeContext<'_>) -> Result<NodeOutput, NodeError> {
        let request = build_request(ctx)?;
        let label = format!("{} {}", request.method, request.url);
        ctx.debug(format!("sending {label}"));
        let requested_url = request.url.to_string();
        let started = Instant::now();
        let response = match crate::io::run(ctx, send(request)).await? {
            Ok(response) => response,
            // No answer at all. A cancelled step never gets here: that is the `?` above.
            Err(message) => {
                if ctx.get("fail_on_unreachable").as_bool().unwrap_or(true) {
                    return Err(NodeError::new(format!("{label}: {message}")));
                }
                ctx.warn(format!("{label}: {message}"));
                return Ok(NodeOutput::new(json!({
                    "status": 0,
                    "ok": false,
                    "headers": {},
                    "body": "",
                    "json": null,
                    "size": 0,
                    "truncated": false,
                    "url": requested_url,
                    "duration_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "error": message,
                })));
            }
        };

        let ok = (200..300).contains(&response.status);
        let body = String::from_utf8_lossy(&response.body).into_owned();
        let looks_json = response
            .headers
            .get("content-type")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind.contains("json"))
            || body.trim_start().starts_with(['{', '[']);
        let parsed = if looks_json && !response.truncated {
            serde_json::from_str::<Value>(&body).unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let summary = format!(
            "{label} → {} {} ({} bytes, {} ms)",
            response.status,
            response.reason,
            response.body.len(),
            response.duration_ms
        );
        if response.truncated {
            ctx.warn("the response was longer than the limit and has been cut");
        }
        if !ok && ctx.get("fail_on_error").as_bool().unwrap_or(true) {
            let preview: String = body.trim().chars().take(300).collect();
            return Err(NodeError::new(if preview.is_empty() {
                format!("{label} returned {} {}", response.status, response.reason)
            } else {
                format!(
                    "{label} returned {} {}: {preview}",
                    response.status, response.reason
                )
            }));
        }
        if ok {
            ctx.info(summary);
        } else {
            ctx.warn(summary);
        }
        Ok(NodeOutput::new(json!({
            "status": response.status,
            "ok": ok,
            "headers": response.headers,
            "body": body,
            "json": parsed,
            "size": response.body.len(),
            "truncated": response.truncated,
            "url": response.url,
            "duration_ms": response.duration_ms,
            "error": "",
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use das_core::testing::NodeTester;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};
    use std::thread;

    /// What the test server saw of one request.
    #[derive(Debug, Clone, Default)]
    struct Seen {
        method: String,
        target: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl Seen {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        }
    }

    /// A tiny HTTP/1.1 server on a random local port. Nothing in these tests leaves the machine.
    struct Server {
        base: String,
        seen: Arc<Mutex<Vec<Seen>>>,
    }

    fn respond(stream: &mut TcpStream, status: &str, headers: &[(&str, &str)], body: &[u8]) {
        let mut head = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
        let _ = stream.flush();
    }

    fn handle(mut stream: TcpStream, seen: &Mutex<Vec<Seen>>) {
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let mut parts = line.split_whitespace();
        let mut request = Seen {
            method: parts.next().unwrap_or_default().to_owned(),
            target: parts.next().unwrap_or_default().to_owned(),
            ..Seen::default()
        };
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = line.trim().split_once(':') {
                request
                    .headers
                    .push((name.trim().to_owned(), value.trim().to_owned()));
            }
        }
        let length = request
            .header("content-length")
            .and_then(|length| length.parse::<usize>().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; length];
        let _ = reader.read_exact(&mut body);
        request.body = String::from_utf8_lossy(&body).into_owned();
        seen.lock().expect("lock").push(request.clone());

        let path = request.target.split('?').next().unwrap_or_default();
        match path {
            "/json" => respond(
                &mut stream,
                "200 OK",
                &[
                    ("Content-Type", "application/json"),
                    ("X-Test", "one"),
                    ("X-Test", "two"),
                ],
                br#"{"items":[1,2,3],"name":"das"}"#,
            ),
            "/echo" => respond(
                &mut stream,
                "200 OK",
                &[("Content-Type", "text/plain")],
                request.body.as_bytes(),
            ),
            "/missing" => respond(&mut stream, "404 Not Found", &[], b"no such thing"),
            "/redirect" => respond(&mut stream, "302 Found", &[("Location", "/json")], b""),
            "/big" => respond(&mut stream, "200 OK", &[], &vec![b'x'; 5000]),
            "/slow" => {
                thread::sleep(Duration::from_secs(3));
                respond(&mut stream, "200 OK", &[], b"late");
            }
            "/empty" => respond(&mut stream, "204 No Content", &[], b""),
            _ => respond(
                &mut stream,
                "500 Internal Server Error",
                &[],
                b"unexpected path",
            ),
        }
    }

    fn server() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let log = Arc::clone(&log);
                thread::spawn(move || handle(stream, &log));
            }
        });
        Server { base, seen }
    }

    impl Server {
        fn last(&self) -> Seen {
            self.seen
                .lock()
                .expect("lock")
                .last()
                .cloned()
                .expect("a request arrived")
        }

        fn run(&self, path: &str, mut config: Value) -> Result<Value, NodeError> {
            config["url"] = json!(format!("{}{path}", self.base));
            NodeTester::new()
                .config(config)
                .run(&HttpRequest)
                .map(|out| out.data)
        }
    }

    #[test]
    fn get_returns_status_headers_and_parsed_json() {
        let server = server();
        let out = server
            .run(
                "/json",
                json!({ "query": { "q": "a b&c", "n": "1" }, "headers": { "X-Token": "secret" } }),
            )
            .expect("succeeds");
        assert_eq!(out["status"], 200);
        assert_eq!(out["ok"], true);
        assert_eq!(out["json"]["items"][2], 3);
        assert_eq!(out["json"]["name"], "das");
        assert_eq!(out["headers"]["content-type"], "application/json");
        assert_eq!(out["headers"]["x-test"], "one, two");
        assert_eq!(out["size"], 30);
        assert_eq!(out["truncated"], false);

        let seen = server.last();
        assert_eq!(seen.method, "GET");
        assert!(seen.target.contains("q=a+b%26c"), "{}", seen.target);
        assert!(seen.target.contains("n=1"), "{}", seen.target);
        assert_eq!(seen.header("x-token"), Some("secret"));
        assert!(
            seen.header("user-agent")
                .expect("agent")
                .starts_with("DesktopAutomationStudio/")
        );
    }

    #[test]
    fn bodies_are_sent_as_json_text_and_form() {
        let server = server();
        let out = server
            .run("/echo", json!({ "method": "POST", "body_type": "json", "body_json": { "a": [1, true], "b": "x" } }))
            .expect("succeeds");
        assert_eq!(
            out["json"],
            json!({ "a": [1, true], "b": "x" }),
            "JSON-looking text is parsed"
        );
        assert_eq!(
            server.last().header("content-type"),
            Some("application/json")
        );
        assert_eq!(server.last().method, "POST");

        let out = server
            .run(
                "/echo",
                json!({ "method": "PUT", "body_type": "text", "body_text": "héllo" }),
            )
            .expect("succeeds");
        assert_eq!(out["body"], "héllo");
        assert_eq!(out["json"], Value::Null);
        assert_eq!(
            server.last().header("content-type"),
            Some("text/plain; charset=utf-8")
        );

        let out = server
            .run(
                "/echo",
                json!({
                    "method": "PATCH",
                    "body_type": "form",
                    "body_form": { "name": "A & B", "x": "1=2" },
                    "headers": { "Content-Type": "application/x-www-form-urlencoded; charset=utf-8" },
                }),
            )
            .expect("succeeds");
        assert_eq!(out["body"], "name=A+%26+B&x=1%3D2");
        assert_eq!(
            server.last().header("content-type"),
            Some("application/x-www-form-urlencoded; charset=utf-8"),
            "an explicit header wins"
        );
    }

    #[test]
    fn error_statuses_fail_unless_asked_not_to() {
        let server = server();
        let err = server.run("/missing", json!({})).expect_err("fails");
        let message = err.to_string();
        assert!(message.contains("returned 404 Not Found"), "{message}");
        assert!(message.contains("no such thing"), "{message}");
        assert!(message.starts_with("GET http://127.0.0.1"), "{message}");

        let out = server
            .run("/missing", json!({ "fail_on_error": false }))
            .expect("continues");
        assert_eq!(out["status"], 404);
        assert_eq!(out["ok"], false);
        assert_eq!(out["body"], "no such thing");

        let out = server
            .run("/empty", json!({ "method": "DELETE" }))
            .expect("succeeds");
        assert_eq!(
            (out["status"].as_u64(), out["body"].as_str()),
            (Some(204), Some(""))
        );
    }

    #[test]
    fn redirects_are_followed_only_when_enabled() {
        let server = server();
        let out = server.run("/redirect", json!({})).expect("follows");
        assert_eq!(out["status"], 200);
        assert!(out["url"].as_str().expect("url").ends_with("/json"));

        let out = server
            .run(
                "/redirect",
                json!({ "follow_redirects": false, "fail_on_error": false }),
            )
            .expect("stops");
        assert_eq!(out["status"], 302);
        assert_eq!(out["headers"]["location"], "/json");
    }

    #[test]
    fn large_bodies_are_capped() {
        let server = server();
        let out = server
            .run("/big", json!({ "max_response_kb": 1 }))
            .expect("succeeds");
        assert_eq!(out["size"], 1024);
        assert_eq!(out["body"].as_str().expect("body").len(), 1024);
        assert_eq!(out["truncated"], true);
    }

    #[test]
    fn timeouts_connection_errors_and_bad_urls_are_reported() {
        let server = server();
        let started = Instant::now();
        let err = server
            .run("/slow", json!({ "timeout": 0.3 }))
            .expect_err("times out");
        assert!(err.to_string().contains("timed out after 0.3 s"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(2));

        // A port nothing listens on.
        let port = TcpListener::bind("127.0.0.1:0")
            .expect("bind")
            .local_addr()
            .expect("addr")
            .port();
        let err = NodeTester::new()
            .config(json!({ "url": format!("http://127.0.0.1:{port}/"), "timeout": 5 }))
            .run(&HttpRequest)
            .expect_err("refused");
        assert!(err.to_string().contains("could not connect"), "{err}");

        // The same two failures continue with `ok` false when asked to.
        let out = NodeTester::new()
            .config(json!({
                "url": format!("http://127.0.0.1:{port}/health"),
                "timeout": 5,
                "fail_on_unreachable": false,
            }))
            .run(&HttpRequest)
            .expect("continues")
            .data;
        assert_eq!((&out["status"], &out["ok"]), (&json!(0), &json!(false)));
        assert!(
            out["error"]
                .as_str()
                .expect("error")
                .contains("could not connect"),
            "{out}"
        );
        assert_eq!(out["url"], format!("http://127.0.0.1:{port}/health"));
        assert_eq!((&out["body"], &out["json"]), (&json!(""), &Value::Null));
        let out = server
            .run(
                "/slow",
                json!({ "timeout": 0.3, "fail_on_unreachable": false }),
            )
            .expect("continues");
        assert_eq!(out["status"], 0);
        assert!(
            out["error"].as_str().expect("error").contains("timed out"),
            "{out}"
        );
        // An answer has no error text, and an error status is still governed by its own switch.
        assert_eq!(server.run("/json", json!({})).expect("ok")["error"], "");
        server
            .run("/missing", json!({ "fail_on_unreachable": false }))
            .expect_err("a 404 still fails");

        for (url, expected) in [
            ("not a url", "is not valid"),
            ("ftp://example.com/x", "only http and https"),
        ] {
            let err = NodeTester::new()
                .config(json!({ "url": url }))
                .run(&HttpRequest)
                .expect_err("fails");
            assert!(err.to_string().contains(expected), "{err}");
        }
        let err = server
            .run("/json", json!({ "headers": { "bad header": "x" } }))
            .expect_err("fails");
        assert!(err.to_string().contains("not a valid header name"), "{err}");
    }

    #[test]
    fn cancellation_aborts_a_request_in_flight() {
        let server = server();
        let mut tester =
            NodeTester::new().config(json!({ "url": format!("{}/slow", server.base) }));
        let token = tester.cancel_token();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            token.cancel();
        });
        let started = Instant::now();
        assert_eq!(tester.run(&HttpRequest), Err(NodeError::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(2));
        canceller.join().expect("canceller");
    }

    /// TLS needs the real internet, so this only runs on request:
    /// `cargo test -p das-nodes -- --ignored https`.
    #[test]
    #[ignore = "needs internet access"]
    fn https_works_against_a_real_server() {
        let out = NodeTester::new()
            .config(json!({ "url": "https://example.com/", "timeout": 20 }))
            .run(&HttpRequest)
            .expect("https request succeeds")
            .data;
        assert_eq!(out["status"], 200);
        assert!(
            out["body"]
                .as_str()
                .expect("body")
                .contains("Example Domain")
        );
    }

    #[test]
    fn a_json_body_stored_as_text_is_sent_once_encoded() {
        let server = server();
        // What the engine hands over for `{ "n": {{ input.count }} }` after rendering.
        let out = server
            .run(
                "/echo",
                json!({ "method": "POST", "body_type": "json", "body_json": "{ \"n\": 3, \"tags\": [\"a\"] }" }),
            )
            .expect("succeeds");
        assert_eq!(out["json"], json!({ "n": 3, "tags": ["a"] }));
        assert_eq!(
            out["body"], r#"{"n":3,"tags":["a"]}"#,
            "not a quoted string"
        );

        let err = server
            .run(
                "/echo",
                json!({ "method": "POST", "body_type": "json", "body_json": "{ \"n\": }" }),
            )
            .expect_err("invalid JSON text fails");
        assert!(
            err.to_string().contains("JSON body is not valid JSON"),
            "{err}"
        );
    }

    #[test]
    fn form_encoding_escapes_reserved_characters() {
        assert_eq!(
            form_encode(&json!({ "a": "1 2", "b": "é&=" })),
            "a=1+2&b=%C3%A9%26%3D"
        );
        assert_eq!(form_encode(&json!({})), "");
    }
}
