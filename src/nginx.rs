//! nginx.conf parser and config model.
//!
//! Faithful to nginx(8)/nginx.conf(5): `directive args;` and
//! `block { ... }` syntax, `#` comments, quoted strings, `include`
//! glob expansion, and the events/http/server/location/upstream
//! hierarchy. Provides semantic accessors for common directives.

use std::path::{Path, PathBuf};

/// A single config node: either a directive or a block.
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    /// `name arg1 arg2 ... ;`
    Directive {
        name: String,
        args: Vec<String>,
        line: usize,
    },
    /// `name arg? { ... }`
    Block {
        name: String,
        args: Vec<String>,
        children: Vec<Node>,
        line: usize,
    },
}

impl Node {
    pub fn name(&self) -> &str {
        match self {
            Node::Directive { name, .. } | Node::Block { name, .. } => name,
        }
    }
    pub fn line(&self) -> usize {
        match self {
            Node::Directive { line, .. } | Node::Block { line, .. } => *line,
        }
    }
    pub fn args(&self) -> &[String] {
        match self {
            Node::Directive { args, .. } | Node::Block { args, .. } => args,
        }
    }
    pub fn children(&self) -> &[Node] {
        match self {
            Node::Block { children, .. } => children,
            Node::Directive { .. } => &[],
        }
    }
    pub fn is_block(&self) -> bool {
        matches!(self, Node::Block { .. })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParseError {
    /// Unexpected `}` — closes a block that isn't open.
    UnbalancedClose { line: usize },
    /// EOF while a block is open.
    UnclosedBlock { name: String, line: usize },
    /// Directive missing terminating `;` before `}` or EOF.
    MissingSemicolon { name: String, line: usize },
}

/// A lexical token with source line.
#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String, usize),
    LBrace(usize),
    RBrace(usize),
    Semi(usize),
}

/// Tokenizer: words, `{`, `}`, `;`, quoted strings, `#` comments.
fn tokenize(text: &str) -> Vec<Tok> {
    let mut toks = Vec::new();
    let mut chars = text.chars().peekable();
    let mut line = 1usize;
    let mut word = String::new();
    let mut word_line = 1usize;
    let mut in_word = false;
    let mut quote: Option<char> = None;

    macro_rules! flush {
        () => {
            if in_word {
                toks.push(Tok::Word(std::mem::take(&mut word), word_line));
                in_word = false;
            }
        };
    }

    while let Some(c) = chars.next() {
        if c == '\n' {
            line += 1;
        }
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else {
                    word.push(c);
                }
                continue;
            }
            None => match c {
                '#' => {
                    flush!();
                    for c2 in chars.by_ref() {
                        if c2 == '\n' {
                            line += 1;
                            break;
                        }
                    }
                }
                '"' | '\'' => {
                    if !in_word {
                        in_word = true;
                        word_line = line;
                        word.clear();
                    }
                    quote = Some(c);
                }
                '{' => {
                    flush!();
                    toks.push(Tok::LBrace(line));
                }
                '}' => {
                    flush!();
                    toks.push(Tok::RBrace(line));
                }
                ';' => {
                    flush!();
                    toks.push(Tok::Semi(line));
                }
                c if c.is_whitespace() => flush!(),
                _ => {
                    if !in_word {
                        in_word = true;
                        word_line = line;
                        word.clear();
                    }
                    word.push(c);
                }
            },
        }
    }
    if in_word {
        toks.push(Tok::Word(word, word_line));
    }
    toks
}

/// Parse nginx.conf text into a node tree.
pub fn parse(text: &str) -> Result<Vec<Node>, ParseError> {
    let toks = tokenize(text);
    let mut pos = 0usize;
    // stack frames: (name, args, line, children)
    let mut stack: Vec<(String, Vec<String>, usize, Vec<Node>)> = Vec::new();
    let mut roots: Vec<Node> = Vec::new();

    while pos < toks.len() {
        // collect word run
        let mut words: Vec<(String, usize)> = Vec::new();
        while pos < toks.len() {
            if let Tok::Word(w, l) = &toks[pos] {
                words.push((w.clone(), *l));
                pos += 1;
            } else {
                break;
            }
        }
        let first_line = words.first().map(|(_, l)| *l).unwrap_or(0);
        match toks.get(pos) {
            Some(Tok::LBrace(_)) => {
                pos += 1;
                let (name, args) = if words.is_empty() {
                    ("{}".to_string(), vec![])
                } else {
                    (
                        words[0].0.clone(),
                        words[1..].iter().map(|(w, _)| w.clone()).collect(),
                    )
                };
                stack.push((name, args, first_line, vec![]));
            }
            Some(Tok::Semi(_)) => {
                pos += 1;
                if words.is_empty() {
                    continue; // stray ';'
                }
                let name = words[0].0.clone();
                let args: Vec<String> = words[1..].iter().map(|(w, _)| w.clone()).collect();
                let node = Node::Directive {
                    name,
                    args,
                    line: first_line,
                };
                if let Some((_, _, _, ch)) = stack.last_mut() {
                    ch.push(node);
                } else {
                    roots.push(node);
                }
            }
            Some(Tok::RBrace(_)) => {
                pos += 1;
                if !words.is_empty() {
                    return Err(ParseError::MissingSemicolon {
                        name: words[0].0.clone(),
                        line: first_line,
                    });
                }
                let Some((name, args, line, children)) = stack.pop() else {
                    return Err(ParseError::UnbalancedClose { line: first_line });
                };
                let node = Node::Block {
                    name,
                    args,
                    children,
                    line,
                };
                if let Some((_, _, _, ch)) = stack.last_mut() {
                    ch.push(node);
                } else {
                    roots.push(node);
                }
            }
            None => {
                if !words.is_empty() {
                    return Err(ParseError::MissingSemicolon {
                        name: words[0].0.clone(),
                        line: first_line,
                    });
                }
                break;
            }
            _ => unreachable!(),
        }
    }

    if let Some((name, _, line, _)) = stack.last() {
        return Err(ParseError::UnclosedBlock {
            name: name.clone(),
            line: *line,
        });
    }
    Ok(roots)
}

// ---------------- semantic accessors ----------------

/// Find all descendant blocks with a given name.
pub fn find_blocks<'a>(nodes: &'a [Node], name: &str) -> Vec<&'a Node> {
    let mut out = Vec::new();
    for n in nodes {
        if n.is_block() && n.name() == name {
            out.push(n);
        }
        out.extend(find_blocks(n.children(), name));
    }
    out
}

/// Find all directives (at any depth) with a given name.
pub fn find_directives<'a>(nodes: &'a [Node], name: &str) -> Vec<&'a Node> {
    let mut out = Vec::new();
    for node in nodes {
        if let Node::Directive { name: dname, .. } = node {
            if dname == name {
                out.push(node);
            }
        }
        out.extend(find_directives(node.children(), name));
    }
    out
}

/// First directive value helper.
pub fn directive_value<'a>(nodes: &'a [Node], name: &str) -> Option<&'a str> {
    find_directives(nodes, name)
        .first()
        .and_then(|n| n.args().first())
        .map(|s| s.as_str())
}

/// http {} block accessor.
pub fn http_block(roots: &[Node]) -> Option<&Node> {
    find_blocks(roots, "http").into_iter().next()
}

/// server {} blocks inside http (or top-level). find_blocks already
/// recurses, so a single pass covers both.
pub fn servers(roots: &[Node]) -> Vec<&Node> {
    find_blocks(roots, "server")
}

/// A server's listen addresses.
pub fn listen_addrs(server: &Node) -> Vec<String> {
    find_directives(server.children(), "listen")
        .iter()
        .filter_map(|n| n.args().first().cloned())
        .collect()
}

/// A server's server_name values.
pub fn server_names(server: &Node) -> Vec<String> {
    find_directives(server.children(), "server_name")
        .iter()
        .flat_map(|n| n.args().iter().cloned())
        .collect()
}

/// location blocks within a server (any depth, but typically direct).
pub fn locations(server: &Node) -> Vec<&Node> {
    find_blocks(server.children(), "location")
}

/// upstream {} blocks and their server members.
pub fn upstreams(roots: &[Node]) -> Vec<(&Node, Vec<String>)> {
    find_blocks(roots, "upstream")
        .into_iter()
        .map(|u| {
            // upstream members are `server addr;` DIRECTIVES, not blocks
            let members = find_directives(u.children(), "server")
                .iter()
                .filter_map(|s| s.args().first().cloned())
                .collect();
            (u, members)
        })
        .collect()
}

/// include directive paths (unexpanded).
pub fn includes(nodes: &[Node]) -> Vec<String> {
    find_directives(nodes, "include")
        .iter()
        .flat_map(|n| n.args().iter().cloned())
        .collect()
}

/// Expand `include` directives against a filesystem root.
/// `root` is the prefix for relative paths and the base for globs.
pub fn expand_includes(nodes: &[Node], root: &Path, depth: usize) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    if depth > 16 {
        return Ok(out); // include cycle guard
    }
    for inc in includes(nodes) {
        let path = if Path::new(&inc).is_absolute() {
            PathBuf::from(&inc)
        } else {
            // nginx resolves relative to prefix (usually /etc/nginx)
            root.join(&inc)
        };
        // glob support: *, ?
        if inc.contains('*') || inc.contains('?') {
            if let Some(dir) = path.parent() {
                if let Ok(rd) = std::fs::read_dir(dir) {
                    for ent in rd.flatten() {
                        let name = ent.file_name().to_string_lossy().to_string();
                        if glob_match(&inc, &name) || glob_match_path(&inc, &ent.path(), root) {
                            out.push(ent.path());
                        }
                    }
                }
            }
        } else if path.exists() {
            out.push(path);
        }
    }
    Ok(out)
}

fn glob_match(pat: &str, name: &str) -> bool {
    glob_match_impl(pat.as_bytes(), name.as_bytes())
}

fn glob_match_path(pat: &str, path: &Path, root: &Path) -> bool {
    // match pattern tail against full path string for patterns like
    // "conf.d/*.conf" — compare against path relative to root
    let rel = path.strip_prefix(root).unwrap_or(path);
    let relstr = rel.to_string_lossy();
    glob_match(pat, &relstr) || glob_match(pat, &path.to_string_lossy())
}

fn glob_match_impl(pat: &[u8], s: &[u8]) -> bool {
    // classic glob: * (any seq), ? (one char)
    if pat.is_empty() {
        return s.is_empty();
    }
    match pat[0] {
        b'*' => {
            // collapse consecutive '*'
            let mut i = 0;
            while i < pat.len() && pat[i] == b'*' {
                i += 1;
            }
            if i == pat.len() {
                return true;
            }
            for j in 0..=s.len() {
                if glob_match_impl(&pat[i..], &s[j..]) {
                    return true;
                }
            }
            false
        }
        b'?' => !s.is_empty() && glob_match_impl(&pat[1..], &s[1..]),
        c => !s.is_empty() && s[0] == c && glob_match_impl(&pat[1..], &s[1..]),
    }
}

/// Validation issues.
#[derive(Debug, Clone, PartialEq)]
pub enum NginxIssue {
    /// http block missing.
    NoHttp,
    /// server block with no listen.
    ServerNoListen { index: usize },
    /// location with neither proxy_pass nor root/alias nor return.
    LocationNoHandler { path: String },
    /// upstream referenced by proxy_pass but undefined.
    UndefinedUpstream { name: String },
    /// duplicate server_name across servers on same listen (warning-level).
    DuplicateServerName { name: String },
}

/// Static checks.
pub fn validate(roots: &[Node]) -> Vec<NginxIssue> {
    let mut issues = Vec::new();
    if http_block(roots).is_none() && servers(roots).is_empty() {
        issues.push(NginxIssue::NoHttp);
    }
    let ups: Vec<String> = upstreams(roots)
        .iter()
        .filter_map(|(u, _)| u.args().first().cloned())
        .collect();
    let mut seen_names: std::collections::BTreeMap<String, usize> = Default::default();
    for (i, srv) in servers(roots).iter().enumerate() {
        if listen_addrs(srv).is_empty() {
            issues.push(NginxIssue::ServerNoListen { index: i });
        }
        for n in server_names(srv) {
            *seen_names.entry(n).or_insert(0) += 1;
        }
        for loc in locations(srv) {
            let path = loc.args().first().cloned().unwrap_or_default();
            let has_handler = !find_directives(loc.children(), "proxy_pass").is_empty()
                || !find_directives(loc.children(), "root").is_empty()
                || !find_directives(loc.children(), "alias").is_empty()
                || !find_directives(loc.children(), "return").is_empty()
                || !find_directives(loc.children(), "uwsgi_pass").is_empty()
                || !find_directives(loc.children(), "fastcgi_pass").is_empty();
            if !has_handler {
                issues.push(NginxIssue::LocationNoHandler { path });
            }
            // proxy_pass http://name → upstream check
            for pp in find_directives(loc.children(), "proxy_pass") {
                if let Some(target) = pp.args().first() {
                    if let Some(rest) = target.strip_prefix("http://") {
                        let host = rest.split('/').next().unwrap_or("");
                        if !host.contains(':') && !ups.iter().any(|u| u == host) && !host.is_empty()
                        {
                            // could be a literal host — only flag obvious upstream refs
                            // nginx allows literal hosts too; flag only if it looks
                            // like a bare name without dot (upstream convention)
                            if !host.contains('.') {
                                issues.push(NginxIssue::UndefinedUpstream {
                                    name: host.to_string(),
                                });
                            }
                        }
                    }
                }
            }
        }
    }
    for (name, count) in seen_names {
        if count > 1 {
            issues.push(NginxIssue::DuplicateServerName { name });
        }
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONF: &str = r#"
user nginx;
worker_processes auto;
pid /run/nginx.pid;

events {
    worker_connections 1024;
}

http {
    include mime.types;
    default_type application/octet-stream;

    upstream backend {
        server 127.0.0.1:8080;
        server 127.0.0.1:8081 weight=2;
    }

    server {
        listen 80;
        server_name example.com www.example.com;

        location / {
            proxy_pass http://backend;
        }

        location /static/ {
            alias /var/www/static/;
        }

        location = /health {
            return 200 "ok";
        }
    }

    server {
        listen 443 ssl;
        server_name secure.example.com;
        ssl_certificate /etc/ssl/cert.pem;
    }
}
"#;

    #[test]
    fn parses_hierarchy() {
        let roots = parse(CONF).unwrap();
        let http = http_block(&roots).unwrap();
        assert_eq!(http.name(), "http");
        let srvs = servers(&roots);
        assert_eq!(srvs.len(), 2);
        let s0 = srvs[0];
        assert_eq!(listen_addrs(s0), vec!["80".to_string()]);
        assert_eq!(
            server_names(s0),
            vec!["example.com".to_string(), "www.example.com".to_string()]
        );
        let locs = locations(s0);
        assert_eq!(locs.len(), 3);
        assert_eq!(locs[0].args(), &["/".to_string()]);
        let ups = upstreams(&roots);
        assert_eq!(ups.len(), 1);
        assert_eq!(ups[0].0.args(), &["backend".to_string()]);
        assert_eq!(
            ups[0].1,
            vec!["127.0.0.1:8080".to_string(), "127.0.0.1:8081".to_string()]
        );
        assert_eq!(includes(&roots), vec!["mime.types".to_string()]);
    }

    #[test]
    fn handles_quoted_and_comments() {
        let roots = parse("server {\n  # comment\n  server_name \"my host\";\n}\n").unwrap();
        let s = servers(&roots)[0];
        // "my host" tokenizes as single word "my host"
        assert_eq!(server_names(s), vec!["my host".to_string()]);
    }

    #[test]
    fn errors() {
        assert!(matches!(
            parse("}"),
            Err(ParseError::UnbalancedClose { .. })
        ));
        assert!(matches!(
            parse("events {"),
            Err(ParseError::UnclosedBlock { .. })
        ));
    }

    #[test]
    fn glob_matching() {
        assert!(glob_match("*.conf", "nginx.conf"));
        assert!(!glob_match("*.conf", "nginx.conf.bak"));
        assert!(glob_match("conf.d/*.conf", "conf.d/a.conf"));
        assert!(glob_match("a?c", "abc"));
        assert!(!glob_match("a?c", "ac"));
    }

    #[test]
    fn validate_issues() {
        let roots = parse(CONF).unwrap();
        let issues = validate(&roots);
        // all servers have listen; locations have handlers; upstream defined
        assert!(issues.is_empty(), "unexpected issues: {:?}", issues);

        let bad = parse("http {\n server {\n  location /x {}\n }\n}\n").unwrap();
        let iss = validate(&bad);
        assert!(iss.contains(&NginxIssue::ServerNoListen { index: 0 }));
        assert!(iss
            .iter()
            .any(|i| matches!(i, NginxIssue::LocationNoHandler { .. })));
    }
}
