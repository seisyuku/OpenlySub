//! Local HTTP server that lets a streaming app's browser source show the overlay: it serves the overlay page
//! and pushes the same events the desktop overlay gets as Server-Sent Events on `/events`.
//! Bound to 127.0.0.1 only, and only while the user has the browser source option turned on.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// A file the server answers with: request path, content type, body.
pub type File = (&'static str, &'static str, &'static str);

/// A stalled browser source must not hold up the session thread that sends the captions.
const IO_TIMEOUT: Duration = Duration::from_secs(2);

/// The connected browser sources. It outlives the server, so senders need not know whether one runs.
#[derive(Default)]
pub struct Hub {
    clients: Mutex<Subscribers>,
}

struct Client {
    owner: Arc<AtomicBool>,
    queue: mpsc::SyncSender<Arc<str>>,
}

#[derive(Default)]
struct Subscribers {
    streams: Vec<Client>,
    session: Option<u64>,
    settings: String,
    preview: bool,
}

impl Subscribers {
    fn broadcast(&mut self, event: &str, json: &str) {
        let msg: Arc<str> = frame(event, json).into();
        // Bound latency and memory. EventSource reconnects after a slow writer falls behind.
        self.streams.retain(|c| !c.owner.load(Ordering::Acquire) && c.queue.try_send(msg.clone()).is_ok());
    }
}

fn frame(event: &str, json: &str) -> String {
    format!("event: {event}\ndata: {json}\n\n")
}

impl Hub {
    /// Sends one event to every client and forgets the clients that have gone away.
    /// `json` must be a single line, which is what serde_json writes.
    pub fn send(&self, event: &str, json: &str) {
        let mut clients = self.clients.lock().unwrap();
        if event == "overlay-preview" { clients.preview = json == "true"; }
        clients.broadcast(event, json);
    }

    pub fn reset_session(&self, id: u64) {
        let mut clients = self.clients.lock().unwrap();
        clients.session = Some(id);
        clients.broadcast("session-reset", &id.to_string());
    }

    pub fn set_settings(&self, json: String) {
        let mut clients = self.clients.lock().unwrap();
        clients.broadcast("settings", &json);
        clients.settings = json;
    }
}

/// The running server. Dropping it closes the port and disconnects the browser sources.
pub struct Server {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
}

impl Server {
    pub fn port(&self) -> u16 {
        self.addr.port()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the accept loop so it sees the flag.
        let _ = TcpStream::connect(self.addr);
    }
}

pub fn serve(port: u16, files: &'static [File], hub: Arc<Hub>) -> io::Result<Server> {
    Ok(prepare(port, files, hub)?.activate())
}

/// Bind and reserve the worker, but serve no requests until the settings commit.
pub struct Prepared(mpsc::Sender<()>, Server);

impl Prepared {
    pub fn activate(self) -> Server {
        let _ = self.0.send(());
        self.1
    }
}

pub fn prepare(port: u16, files: &'static [File], hub: Arc<Hub>) -> io::Result<Prepared> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let addr = listener.local_addr()?;
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let (activate, ready) = mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        if ready.recv().is_err() { return; }
        // shortcut: one request at a time on this thread, enough for a few local browser sources;
        // move to a thread per connection if a slow client ever delays another.
        for stream in listener.incoming() {
            if stopped.load(Ordering::SeqCst) {
                break;
            }
            if let Ok(stream) = stream {
                let _ = handle(stream, addr.port(), files, &hub, &stopped);
            }
        }
        // Close the port before the streams, so nothing can connect once they have ended.
        drop(listener);
        hub.clients.lock().unwrap().streams.retain(|c| !Arc::ptr_eq(&c.owner, &stopped));
    })?;
    Ok(Prepared(activate, Server { addr, stop }))
}

fn handle(mut stream: TcpStream, port: u16, files: &[File], hub: &Hub, owner: &Arc<AtomicBool>) -> io::Result<()> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut buf = [0u8; 4096];
    let mut len = 0;
    while !buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut buf[len..])?;
        if n == 0 {
            return Ok(());
        }
        len += n;
    }
    let head = String::from_utf8_lossy(&buf[..len]);
    let mut lines = head.lines();
    let mut request = lines.next().unwrap_or("").split(' ');
    let (method, target) = (request.next().unwrap_or(""), request.next().unwrap_or(""));
    let path = target.split('?').next().unwrap_or("");
    // A web page on a domain that resolves to 127.0.0.1 could otherwise read the captions (DNS rebinding).
    let host = lines.filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case("host")).map(|(_, v)| v.trim());
    if !host.is_some_and(|h| h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}")) {
        return respond(&mut stream, "403 Forbidden", "text/plain", "");
    }
    if method != "GET" {
        return respond(&mut stream, "405 Method Not Allowed", "text/plain", "");
    }
    if path == "/events" {
        // The client list is locked from before the settings are read until the client is added,
        // so a settings change in between cannot be missed.
        let mut clients = hub.clients.lock().unwrap();
        if owner.load(Ordering::Acquire) { return Ok(()); }
        let mut hello = frame("settings", &clients.settings);
        if let Some(id) = clients.session { hello += &frame("session-reset", &id.to_string()); }
        if clients.preview { hello += &frame("overlay-preview", "true"); }
        let (queue, rx) = mpsc::sync_channel::<Arc<str>>(128);
        let stopped = owner.clone();
        std::thread::Builder::new().name("subtitle-writer".into()).spawn(move || {
            let headers = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\n\r\n{hello}");
            if stream.write_all(headers.as_bytes()).is_err() { return; }
            for msg in rx {
                if stopped.load(Ordering::Acquire) || stream.write_all(msg.as_bytes()).is_err() { break; }
            }
        })?;
        clients.streams.push(Client { owner: owner.clone(), queue });
        return Ok(());
    }
    match files.iter().find(|f| f.0 == path) {
        Some((_, mime, body)) => respond(&mut stream, "200 OK", mime, body),
        None => respond(&mut stream, "404 Not Found", "text/plain", ""),
    }
}

fn respond(stream: &mut TcpStream, status: &str, mime: &str, body: &str) -> io::Result<()> {
    // no-store: an app update must not leave an old overlay page in the browser source's cache.
    let head = format!("HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", body.len());
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILES: &[File] = &[("/", "text/html; charset=utf-8", "<p>overlay</p>")];

    fn request(port: u16, path: &str, host: &str) -> TcpStream {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(s, "GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
        s
    }

    fn body(mut s: TcpStream) -> String {
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    /// Reads from an open event stream until `end` has arrived.
    fn read_until(s: &mut TcpStream, end: &str) -> String {
        let mut out = String::new();
        let mut buf = [0u8; 1024];
        while !out.contains(end) {
            let n = s.read(&mut buf).unwrap();
            assert!(n > 0, "stream closed after {out:?}");
            out.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        out
    }

    #[test]
    fn changing_ports_does_not_disconnect_the_new_subscribers() {
        let hub = Arc::new(Hub::default());
        hub.set_settings("1".into());
        let old = serve(0, FILES, hub.clone()).unwrap();
        let connect = |s: &Server| request(s.port(), "/events", &format!("localhost:{}", s.port()));
        let mut first = connect(&old);
        read_until(&mut first, "data: 1");
        assert!(serve(old.port(), FILES, hub.clone()).is_err());
        hub.set_settings("2".into());
        read_until(&mut first, "data: 2");
        let new = serve(0, FILES, hub.clone()).unwrap();
        let mut second = connect(&new);
        read_until(&mut second, "data: 2");
        drop(old);
        assert_eq!(body(first), "");
        hub.set_settings("3".into());
        read_until(&mut second, "data: 3");
    }

    #[test]
    fn a_full_client_queue_cannot_delay_another_subscriber() {
        let mut clients = Subscribers::default();
        let (slow, _unread) = mpsc::sync_channel(1);
        let (fast, rx) = mpsc::sync_channel(2);
        for queue in [slow, fast] {
            clients.streams.push(Client { owner: Arc::new(AtomicBool::new(false)), queue });
        }
        clients.broadcast("caption", "1");
        clients.broadcast("caption", "2");
        assert_eq!(clients.streams.len(), 1);
        assert_eq!(rx.try_iter().count(), 2);
    }

    #[test]
    fn reconnect_gets_current_generation_before_new_captions() {
        let hub = Arc::new(Hub::default());
        hub.set_settings("{}".into());
        let server = serve(0, FILES, hub.clone()).unwrap();
        let port = server.port();
        let connect = || request(port, "/events", &format!("127.0.0.1:{port}"));
        let mut first = connect();
        read_until(&mut first, "data: {}");
        hub.reset_session(41);
        read_until(&mut first, "event: session-reset\ndata: 41");
        drop(first);
        hub.reset_session(42);
        let mut second = connect();
        let hello = read_until(&mut second, "event: session-reset\ndata: 42");
        assert!(!hello.contains("data: 41"));
        hub.send("caption", r#"{"session_id":42,"id":0}"#);
        read_until(&mut second, "event: caption");
    }

    #[test]
    fn serves_the_page_and_streams_events_to_local_clients_only() {
        let hub = Arc::new(Hub::default());
        hub.set_settings(r#"{"ui_lang":"ja"}"#.into());
        let server = serve(0, FILES, hub.clone()).unwrap();
        let port = server.port();
        let local = format!("127.0.0.1:{port}");

        let page = body(request(port, "/?layer=1", &local));
        assert!(page.starts_with("HTTP/1.1 200 OK") && page.ends_with("<p>overlay</p>"), "{page}");
        assert!(body(request(port, "/settings.json", &local)).starts_with("HTTP/1.1 404"));
        assert!(body(request(port, "/events", "evil.example")).starts_with("HTTP/1.1 403"), "DNS rebinding");

        // A new client first gets the current settings, then every event sent after it connected.
        let mut events = request(port, "/events", &format!("localhost:{port}"));
        assert!(read_until(&mut events, "\n\n").ends_with("event: settings\ndata: {\"ui_lang\":\"ja\"}\n\n"));
        hub.send("caption", r#"{"id":1}"#);
        assert_eq!(read_until(&mut events, "\n\n"), "event: caption\ndata: {\"id\":1}\n\n");

        // Turning the option off closes the port and the open streams.
        drop(server);
        assert_eq!(body(events), "");
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    }
}
