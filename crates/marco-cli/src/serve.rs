//! `marco serve`: the web UI on localhost. One embedded page plus two JSON
//! endpoints; nothing is fetched from the internet.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use marco_graph::Graph;
use serde_json::json;

const PAGE: &str = include_str!("../ui/index.html");
const ICON: &str = include_str!("../../../assets/icon.svg");

/// Lines of code shown around a location.
const BEFORE: usize = 6;
const AFTER: usize = 14;

pub struct Server {
    graph: String,
    /// Canonical workspace root, for reading source snippets.
    root: Option<PathBuf>,
}

impl Server {
    pub fn new(graph: &Graph, root: Option<&Path>) -> Result<Server> {
        Ok(Server { graph: serde_json::to_string(graph)?, root: root.and_then(|r| r.canonicalize().ok()) })
    }

    pub fn run(&self, port: u16) -> Result<()> {
        let listener = TcpListener::bind(("127.0.0.1", port)).with_context(|| format!("listening on 127.0.0.1:{port}"))?;
        eprintln!("marco is at http://127.0.0.1:{}/ (Ctrl+C to stop)", listener.local_addr()?.port());
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            if let Err(e) = self.handle(stream) {
                eprintln!("request failed: {e:#}");
            }
        }
        Ok(())
    }

    fn handle(&self, mut stream: TcpStream) -> Result<()> {
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line)?;
        let mut parts = line.split_whitespace();
        let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/"));
        if method != "GET" {
            return respond(&mut stream, "405 Method Not Allowed", "text/plain", b"GET only");
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        match path {
            "/" | "/index.html" => respond(&mut stream, "200 OK", "text/html; charset=utf-8", PAGE.as_bytes()),
            "/icon.svg" => respond(&mut stream, "200 OK", "image/svg+xml", ICON.as_bytes()),
            "/api/graph" => respond(&mut stream, "200 OK", "application/json", self.graph.as_bytes()),
            "/api/source" => {
                let body = self.source(query).map(|v| v.to_string());
                match body {
                    Some(b) => respond(&mut stream, "200 OK", "application/json", b.as_bytes()),
                    None => respond(&mut stream, "404 Not Found", "application/json", b"{\"error\":\"no such source\"}"),
                }
            }
            _ => respond(&mut stream, "404 Not Found", "text/plain", b"not found"),
        }
    }

    /// `?file=<rel>&line=<n>`: the lines around a location, only for files inside the root.
    fn source(&self, query: &str) -> Option<serde_json::Value> {
        let root = self.root.as_ref()?;
        let mut file = None;
        let mut line = 1usize;
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=')?;
            match k {
                "file" => file = Some(percent_decode(v)),
                "line" => line = v.parse().ok()?,
                _ => {}
            }
        }
        let rel = file?;
        let path = root.join(&rel).canonicalize().ok()?;
        if !path.starts_with(root) {
            return None;
        }
        let text = std::fs::read_to_string(&path).ok()?;
        let lines: Vec<&str> = text.lines().collect();
        let start = line.saturating_sub(BEFORE).max(1);
        let end = (line + AFTER).min(lines.len());
        let shown: Vec<&str> = lines.get(start - 1..end).unwrap_or(&[]).to_vec();
        Some(json!({ "file": rel, "absolute": path.display().to_string(), "line": line, "start": start, "lines": shown }))
    }
}

fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) -> Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    Ok(())
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b'+', _) => {
                out.push(b' ');
                i += 1;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_paths() {
        assert_eq!(percent_decode("src%2Fa%20b.ts"), "src/a b.ts");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
    }

    #[test]
    fn source_stays_inside_the_root() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let graph = marco_engine::index_sources(&[], &[]).unwrap();
        let s = Server::new(&graph, Some(root)).unwrap();
        assert!(s.source("file=src%2Fmain.rs&line=3").is_some());
        assert!(s.source("file=..%2F..%2FCargo.toml&line=1").is_none());
        assert!(s.source("file=%2Fetc%2Fpasswd&line=1").is_none());
    }
}
