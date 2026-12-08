//! The pretend Node runtime's integration test: a VSIX-shaped package whose entry is plain
//! JavaScript is served over a real `ggs-ext/1` loop — the `initialize` handshake, the
//! launcher convention, `runCommand` through a `ggs.onRequest` handler and through
//! `module.exports.dispatch`, `fs`/timers/promises answering from the runtime's builtins —
//! and a `require('*.node')` crosses the C-ABI JSON dispatch of a real dynamic library
//! is refused with its reason. The last test drives the whole chain through the process
//! host exactly as the app does: install → spawn the bundled `ggs-node` sidecar →
//! handshake → command → stop.

use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

const ID: &str = "acme.js-demo";

/// A writer the test reads responses back from (the same shape `ext_protocol.rs`'s tests use).
#[derive(Clone, Default)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A scratch package directory: `files` maps package-relative paths to contents.
fn make_package(tmp: &Path, files: &[(&str, &str)]) -> PathBuf {
    let package = tmp.join("pkg");
    for (relative, contents) in files {
        let path = package.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
    package
}

/// The request lines, released one at a time: line `next` becomes readable only once
/// response `next - 1` has crossed the shared output. The wire permits pipelining —
/// `serve_plugin_on` answers each request on its own thread — but the app's own discipline
/// is sequential (`ext_process` waits out the `initialize` handshake before its first
/// command), and these tests pin that discipline: a pipelined `runCommand` could otherwise
/// reach the runtime before `initialize` had declared the launcher.
struct OrderedRequests {
    lines: Vec<String>,
    next: usize,
    output: SharedBuf,
}

impl OrderedRequests {
    fn responses_crossed(&self) -> usize {
        self.output
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|b| **b == b'\n')
            .count()
    }
}

impl Read for OrderedRequests {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let available = self.fill_buf()?;
        let take = available.len().min(buf.len());
        buf[..take].copy_from_slice(&available[..take]);
        self.consume(take);
        Ok(take)
    }
}

impl BufRead for OrderedRequests {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        while self.next < self.lines.len() && self.responses_crossed() < self.next {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        if self.next >= self.lines.len() {
            return Ok(&[]);
        }
        Ok(self.lines[self.next].as_bytes())
    }

    fn consume(&mut self, amt: usize) {
        if amt > 0 {
            self.next += 1;
        }
    }
}

/// Serve one package's entry over the protocol with the given request lines, and answer
/// with the parsed `result` values of every response (logs skipped).
fn serve(entry: PathBuf, requests: &[Value]) -> Vec<Result<Value, String>> {
    serve_with_logs(entry, requests).0
}

/// [`serve`], also answering the backend's `$/log` messages in order.
fn serve_with_logs(
    entry: PathBuf,
    requests: &[Value],
) -> (Vec<Result<Value, String>>, Vec<String>) {
    let lines: Vec<String> = requests
        .iter()
        .enumerate()
        .map(|(id, request)| {
            format!(
                "{}\n",
                ggs_proto::request(
                    id as u64 + 1,
                    request["method"].as_str().unwrap(),
                    request["params"].clone(),
                )
            )
        })
        .collect();
    let output = SharedBuf::default();
    let reader = OrderedRequests {
        lines,
        next: 0,
        output: output.clone(),
    };
    ggs_node::serve_on(entry, reader, output.clone());
    let text = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
    // Requests are answered on their own threads, so responses cross in any order: index
    // them by id.
    let mut answers = vec![None; requests.len()];
    let mut logs = Vec::new();
    for line in text.lines() {
        let Ok(wire) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
            // A frame program's host asks (host.env at activation): answer null — enough
            // for the shim to proceed — and keep the responses out of the answers table
            // (their ids live in the host-request id space, above the request ids).
            let host_id = wire["id"].as_u64().unwrap_or_default();
            let mut output = output.0.lock().unwrap();
            use std::io::Write as _;
            let _ = writeln!(output, "{}", ggs_proto::response(host_id, Ok(Value::Null)));
            continue;
        }
        let Some(id) = wire.get("id").and_then(Value::as_u64) else {
            if std::env::var("GGS_TEST_LOGS").is_ok() {
                eprintln!("[log] {}", wire);
            }
            if let Some(message) = wire["params"]["message"].as_str() {
                logs.push(message.to_owned());
            }
            continue; // a `$/log` notification
        };
        let error = wire["error"]["message"].as_str().map(str::to_owned);
        answers[(id - 1) as usize] = Some(match error {
            Some(message) => Err(message),
            None => Ok(wire.get("result").cloned().unwrap_or(Value::Null)),
        });
    }
    let answers = answers
        .into_iter()
        .map(|answer| answer.expect("every request answered"))
        .collect();
    (answers, logs)
}

fn initialize() -> Value {
    json!({ "method": "initialize", "params": {
        "protocolVersion": "ggs-ext/1",
        "extensionId": ID,
        "extensionPath": "/nowhere",
        "workspaceFolders": [],
    }})
}

fn run_command(command: &str, args: Value) -> Value {
    json!({ "method": "runCommand", "params": { "command": command, "args": args } })
}

#[test]
fn stream_web_exports_the_constructors_office_imports() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"web-streams","publisher":"acme","version":"1.0.0","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
const web = require('node:stream/web');
const plain = require('stream/web');
module.exports = { dispatch: () => ({
    readable: typeof web.ReadableStream,
    writable: typeof web.WritableStream,
    transform: typeof web.TransformStream,
    decoder: typeof web.TextDecoderStream,
    encoder: typeof web.TextEncoderStream,
    same: web.ReadableStream === plain.ReadableStream,
    builtin: require('module').builtinModules.includes('stream/web')
}) };
"#,
            ),
        ],
    )
    .join("main.js");

    let answers = serve(entry, &[initialize(), run_command("probe", json!([]))]);
    let result = answers[1].clone().expect("stream/web answers");
    for name in ["readable", "writable", "transform", "decoder", "encoder"] {
        assert_eq!(result[name], "function", "{name} is exported");
    }
    assert_eq!(result["same"], true);
    assert_eq!(result["builtin"], true);
}

#[test]
fn fsync_callbacks_support_kimis_atomic_session_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"fsync","publisher":"acme","version":"1.0.0","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
const fs = require('node:fs');
const path = require('node:path');
const file = path.join(__dirname, 'session.json');
const fd = fs.openSync(file, 'w');
fs.writeSync(fd, '{}');
let sync = 'pending';
let data = 'pending';
fs.fsync(fd, (error) => { sync = error ? String(error) : 'ok'; });
fs.fdatasync(fd, (error) => { data = error ? String(error) : 'ok'; });
fs.closeSync(fd);
module.exports = { dispatch: () => ({ sync, data, contents: fs.readFileSync(file, 'utf8') }) };
"#,
            ),
        ],
    )
    .join("main.js");

    let answers = serve(entry, &[initialize(), run_command("probe", json!([]))]);
    let result = answers[1].clone().expect("fsync callbacks answer");
    assert_eq!(result["sync"], "ok");
    assert_eq!(result["data"], "ok");
    assert_eq!(result["contents"], "{}");
}

#[test]
fn utimes_support_proper_lockfiles_directory_probe() {
    let tmp = tempfile::tempdir().unwrap();
    let lock = tmp.path().join("project.lock");
    let main = format!(
        r#"
const fs = require('node:fs');
const lock = {};
fs.mkdirSync(lock);
module.exports = {{ dispatch: async () => {{
    const first = new Date(Math.ceil(Date.now() / 1000) * 1000 + 5);
    const second = new Date(first.getTime() + 1);
    const third = new Date(first.getTime() + 2);
    fs.utimesSync(lock, first, first);
    const sync = fs.statSync(lock).mtime.getTime();
    await fs.promises.utimes(lock, second, second);
    const promised = fs.statSync(lock).mtime.getTime();
    await new Promise((resolve, reject) => fs.utimes(lock, third, third, (error) => error ? reject(error) : resolve()));
    const callback = fs.statSync(lock).mtime.getTime();
    return {{ sync, promised, callback, expected: [first.getTime(), second.getTime(), third.getTime()] }};
}} }};
"#,
        serde_json::to_string(&lock.display().to_string()).unwrap()
    );
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"utimes","publisher":"acme","version":"1.0.0","main":"main.js"}"#,
            ),
            ("main.js", main.as_str()),
        ],
    )
    .join("main.js");

    let answers = serve(entry, &[initialize(), run_command("probe", json!([]))]);
    let result = answers[1]
        .clone()
        .expect("utimes answers in every calling form");
    let actual = [
        result["sync"].as_f64().unwrap(),
        result["promised"].as_f64().unwrap(),
        result["callback"].as_f64().unwrap(),
    ];
    for (actual, expected) in actual
        .into_iter()
        .zip(result["expected"].as_array().unwrap())
    {
        assert!(
            (actual - expected.as_f64().unwrap()).abs() < 2.0,
            "mtime {actual} does not match {expected}"
        );
    }
}

#[test]
fn url_hash_and_search_params_match_nodes_bootstrap_token_behavior() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"urls","publisher":"acme","version":"1.0.0","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
const { URL, URLSearchParams } = require('node:url');
const url = new URL('http://127.0.0.1:1234/extensionView=true');
url.hash = 't=bootstrap';
const withToken = url.toString();
const params = new URLSearchParams(url.hash.slice(1));
const token = params.get('t');
params.delete('t');
url.hash = params.toString();
const withoutToken = url.toString();
url.hash = '#t=again';
const withPrefixedToken = url.toString();
module.exports = { dispatch: () => ({
    withToken, token, withoutToken, withPrefixedToken,
    hash: url.hash,
    size: params.size,
    keys: [...params.keys()],
    values: [...params.values()]
}) };
"#,
            ),
        ],
    )
    .join("main.js");

    let answers = serve(entry, &[initialize(), run_command("probe", json!([]))]);
    let result = answers[1].clone().expect("URL behavior answers");
    assert_eq!(
        result["withToken"],
        "http://127.0.0.1:1234/extensionView=true#t=bootstrap"
    );
    assert_eq!(result["token"], "bootstrap");
    assert_eq!(
        result["withoutToken"],
        "http://127.0.0.1:1234/extensionView=true"
    );
    assert_eq!(
        result["withPrefixedToken"],
        "http://127.0.0.1:1234/extensionView=true#t=again"
    );
    assert_eq!(result["hash"], "#t=again");
    assert_eq!(result["size"], 0);
    assert_eq!(result["keys"], json!([]));
    assert_eq!(result["values"], json!([]));
}

#[test]
fn url_search_params_accepts_objects_iterables_and_utf8() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"usp","publisher":"acme","version":"1.0.0","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
const fromObj = new URLSearchParams({
    client_id: 'kimi-client',
    grant_type: 'refresh_token',
    refresh_token: 'tok+1/2=3'
});
const fromPairs = new URLSearchParams([['b', '2'], ['a', '1'], ['a', '3']]);
const fromCopy = new URLSearchParams(fromObj);
const utf8 = new URLSearchParams({ q: '你好 world!' });
const parsedUtf8 = new URLSearchParams(utf8.toString());
fromPairs.set('a', 'updated');
fromPairs.sort();
module.exports = { dispatch: () => ({
    objStr: fromObj.toString(),
    copyStr: fromCopy.toString(),
    grantType: fromObj.get('grant_type'),
    pairsStr: fromPairs.toString(),
    utf8Str: utf8.toString(),
    utf8Decoded: parsedUtf8.get('q'),
}) };
"#,
            ),
        ],
    )
    .join("main.js");

    let answers = serve(entry, &[initialize(), run_command("probe", json!([]))]);
    let result = answers[1].clone().expect("URLSearchParams init answers");
    assert_eq!(
        result["objStr"],
        "client_id=kimi-client&grant_type=refresh_token&refresh_token=tok%2B1%2F2%3D3"
    );
    assert_eq!(result["copyStr"], result["objStr"]);
    assert_eq!(result["grantType"], "refresh_token");
    assert_eq!(result["pairsStr"], "a=updated&b=2");
    assert_eq!(result["utf8Str"], "q=%E4%BD%A0%E5%A5%BD+world%21");
    assert_eq!(result["utf8Decoded"], "你好 world!");
}

#[test]
fn an_extensionless_main_activates_as_a_frame_program() {
    // VSIX `main` is frequently extension-less (`./out/extension`) — Node and VS Code
    // resolve it with the JavaScript extensions. The bare path failed the frame-program
    // detection's first file read and the package fell back to the non-frame route (no
    // `vscode` shim), so the class of extensions shipping that shape never activated.
    //
    // The shim file the frame program evaluates (the dev layout prepare writes); a
    // checkout without a built shim skips this suite.
    let shim = std::env::var("GGS_VSCODE_SHIM")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("../target/studio/vscode-shim.cjs"));
    if !shim.is_file() {
        eprintln!("skipping: no vscode-shim.cjs built");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"bare","publisher":"acme","version":"1.0.0","main":"./out/extension"}"#,
            ),
            (
                "out/extension.js",
                r#"
const vscode = require('vscode');
module.exports.activate = function () {
    vscode.commands.registerCommand('bare.probe', () => 'FRAME');
};
"#,
            ),
        ],
    )
    .join("out/extension"); // the manifest's bare main, exactly as the host receives it

    let (requests_tx, requests_rx) = std::sync::mpsc::channel::<String>();
    let (output_tx, output_rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        ggs_node::serve_on(
            entry,
            ChannelReader::from(requests_rx),
            ChannelWriter(output_tx),
        );
    });
    let read_line = || -> String {
        match output_rx.recv_timeout(std::time::Duration::from_secs(60)) {
            Ok(line) => line,
            Err(_) => panic!("the backend fell silent (activation never finished)"),
        }
    };

    let mut next_id = 1u64;
    requests_tx
        .send(ggs_proto::request(
            next_id,
            "initialize",
            json!({
                "protocolVersion": "ggs-ext/1",
                "extensionId": "acme.bare",
                "extensionPath": tmp.path().join("pkg").display().to_string(),
                "workspaceFolders": [],
            }),
        ))
        .unwrap();

    // Answers to the activation's own host asks (host.env and friends) keep the frame
    // program running; the handshake's reply is what the loop waits for.
    let handshake;
    loop {
        let line = read_line();
        let Ok(wire) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
            let id = wire["id"].as_u64().unwrap_or_default();
            let inner = wire["params"]["method"].as_str().unwrap_or_default();
            let answer = if inner == "host.env" {
                json!({ "settings": {}, "language": "en", "state": { "global": {}, "workspace": {} } })
            } else {
                Value::Null
            };
            requests_tx
                .send(ggs_proto::response(id, Ok(answer)))
                .unwrap();
            continue;
        }
        if wire["id"].as_u64() == Some(next_id) {
            handshake = wire;
            break;
        }
    }
    assert_eq!(handshake["result"]["protocolVersion"], "ggs-ext/1");

    // The first command orders behind the queued activation (FIFO): its answer is the
    // activation's settlement — and the registered command's handler answering proves
    // the bare main took the frame-program route (the vscode shim came up).
    next_id += 1;
    requests_tx
        .send(ggs_proto::request(
            next_id,
            "runCommand",
            json!({ "command": "bare.probe", "args": [] }),
        ))
        .unwrap();
    let answer;
    loop {
        let line = read_line();
        let Ok(wire) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
            let id = wire["id"].as_u64().unwrap_or_default();
            requests_tx
                .send(ggs_proto::response(id, Ok(Value::Null)))
                .unwrap();
            continue;
        }
        if wire["id"].as_u64() == Some(next_id) {
            answer = wire;
            break;
        }
    }
    assert_eq!(
        answer["result"], "FRAME",
        "the extensionless main activated as a frame program: {answer:?}"
    );
}

#[test]
fn a_frame_programs_command_arguments_keep_their_undefined_across_the_json_wire() {
    // The host's `executeCommand` reaches a backend command through JSON at both hops
    // (the invoke, the ggs-ext/1 line), and JSON has no undefined: the placeholder
    // arguments a caller passes (`executeCommand('id', sessionId, undefined, …)` —
    // claude-remote's claudeChatRun, and claude-code's own `void 0` slots) landed as
    // null, and a handler that branches on `viewColumn !== void 0` then took the wrong
    // branch and threw `cannot convert 'null' or 'undefined' to object` in Boa — a
    // phone-started new conversation could never open its tab. The dispatch hands the
    // handler the undefined the caller passed (top level only: a null inside an object
    // is data and stays null).
    //
    // The shim file the bootstrap evaluates for a frame program (the dev layout prepare
    // writes); a checkout without a built shim skips this suite.
    let shim = std::env::var("GGS_VSCODE_SHIM")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("../target/studio/vscode-shim.cjs"));
    if !shim.is_file() {
        eprintln!("skipping: no vscode-shim.cjs built");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"args","publisher":"acme","version":"1.0.0","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
const vscode = require('vscode');
module.exports.activate = function () {
    vscode.commands.registerCommand('args.probe', function (a, b, c) {
        return JSON.stringify({
            a: a === undefined ? 'undef' : a === null ? 'null' : String(a),
            b: b === undefined ? 'undef' : b === null ? 'null' : String(b),
            inner: c && c.x === null ? 'null-kept' : 'other',
            arity: arguments.length
        });
    });
};
"#,
            ),
        ],
    )
    .join("main.js");

    let (requests_tx, requests_rx) = std::sync::mpsc::channel::<String>();
    let (output_tx, output_rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        ggs_node::serve_on(
            entry,
            ChannelReader::from(requests_rx),
            ChannelWriter(output_tx),
        );
    });
    let read_line = || -> String {
        match output_rx.recv_timeout(std::time::Duration::from_secs(60)) {
            Ok(line) => line,
            Err(_) => panic!("the backend fell silent (activation never finished)"),
        }
    };

    let mut next_id = 1u64;
    requests_tx
        .send(ggs_proto::request(
            next_id,
            "initialize",
            json!({
                "protocolVersion": "ggs-ext/1",
                "extensionId": "acme.args",
                "extensionPath": tmp.path().join("pkg").display().to_string(),
                "workspaceFolders": [],
            }),
        ))
        .unwrap();
    // The claude-vscode.editor.open shape the host sends: a real value, a placeholder,
    // and an options object carrying a null of its own. The loop answers the activation's
    // own host asks, then takes the handshake.
    let handshake;
    loop {
        let line = read_line();
        let Ok(wire) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
            let id = wire["id"].as_u64().unwrap_or_default();
            let inner = wire["params"]["method"].as_str().unwrap_or_default();
            let answer = if inner == "host.env" {
                json!({ "settings": {}, "language": "en", "state": { "global": {}, "workspace": {} } })
            } else {
                Value::Null
            };
            requests_tx
                .send(ggs_proto::response(id, Ok(answer)))
                .unwrap();
            continue;
        }
        if wire["id"].as_u64() == Some(next_id) {
            handshake = wire;
            break;
        }
    }
    assert_eq!(handshake["result"]["protocolVersion"], "ggs-ext/1");

    next_id += 1;
    requests_tx
        .send(ggs_proto::request(
            next_id,
            "runCommand",
            json!({ "command": "args.probe", "args": ["s1", null, { "x": null }] }),
        ))
        .unwrap();
    let answer;
    loop {
        let line = read_line();
        let Ok(wire) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
            let id = wire["id"].as_u64().unwrap_or_default();
            requests_tx
                .send(ggs_proto::response(id, Ok(Value::Null)))
                .unwrap();
            continue;
        }
        if wire["id"].as_u64() == Some(next_id) {
            answer = wire;
            break;
        }
    }
    let seen: Value = serde_json::from_str(
        answer["result"]
            .as_str()
            .expect("the handler answered a string"),
    )
    .expect("the handler answered JSON");
    assert_eq!(seen["a"], "s1", "the real argument arrives as it was");
    assert_eq!(
        seen["b"], "undef",
        "the wire's null arrives as the undefined the caller passed"
    );
    assert_eq!(
        seen["inner"], "null-kept",
        "a null inside an argument object is data, untouched"
    );
    assert_eq!(seen["arity"], 3, "no argument was dropped or added");
}

#[test]
fn a_module_that_throws_is_removed_from_the_require_cache() {
    // Node's loader: a module that throws mid-evaluation is NOT cached — the standard
    // `try { require('dep') } catch {}` availability probe must be able to retry, and a
    // retry must throw again instead of answering the pre-evaluation partial exports.
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"probe","publisher":"acme","version":"1.0.0","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
let first = 'no-throw';
try { require('./flaky'); } catch (e) { first = 'threw'; }
let second;
try {
    const m = require('./flaky');
    second = 'cached:' + JSON.stringify(m);
} catch (e) { second = 'threw'; }
module.exports = { dispatch: (command) => (command === 'probe' ? { first, second } : null) };
"#,
            ),
            ("package2.json", r#"{}"#),
            (
                "flaky/package.json",
                r#"{"name":"flaky","main":"index.js"}"#,
            ),
            (
                "flaky/index.js",
                "exports.started = true; throw new Error('boom');",
            ),
        ],
    )
    .join("main.js");

    let answers = serve(entry, &[initialize(), run_command("probe", json!([]))]);
    let result = answers[1].clone().expect("the probe answers");
    assert_eq!(result["first"], "threw", "the first require throws");
    assert_eq!(
        result["second"], "threw",
        "the retry throws again instead of answering the cached partial exports"
    );
}

#[test]
fn a_frame_program_serves_its_content_provider_at_the_hosts_provide_call() {
    // The shim file the bootstrap evaluates for a frame program (the dev layout prepare
    // writes); a CI checkout without a built shim skips this suite.
    let shim = std::env::var("GGS_VSCODE_SHIM")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("../target/studio/vscode-shim.cjs"));
    if !shim.is_file() {
        eprintln!("skipping: no vscode-shim.cjs built");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"provider","publisher":"acme","version":"1.0.0","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
const vscode = require('vscode');
vscode.workspace.registerTextDocumentContentProvider('ggsfix', {
    provideTextDocumentContent(uri) { return 'CONTENT:' + uri.path; }
});
"#,
            ),
        ],
    )
    .join("main.js");

    let (requests_tx, requests_rx) = std::sync::mpsc::channel::<String>();
    let (output_tx, output_rx) = std::sync::mpsc::channel::<String>();
    let serve = std::thread::spawn(move || {
        ggs_node::serve_on(
            entry,
            ChannelReader::from(requests_rx),
            ChannelWriter(output_tx),
        );
    });

    let mut next_id = 1u64;
    requests_tx
        .send(ggs_proto::request(
            next_id,
            "initialize",
            json!({
                "protocolVersion": "ggs-ext/1",
                "extensionId": "acme.provider",
                "extensionPath": tmp.path().join("pkg").display().to_string(),
                "workspaceFolders": [],
            }),
        ))
        .unwrap();

    let answer_host_request = |inner: &str| -> Value {
        match inner {
            "host.env" => json!({
                "settings": {},
                "language": "en",
                "appVersion": "0.1.5-test",
                "themeKind": 2,
                "state": { "global": {}, "workspace": {} }
            }),
            _ => Value::Null,
        }
    };
    let read_line = || -> String {
        let raw = match output_rx.recv_timeout(std::time::Duration::from_secs(60)) {
            Ok(line) => line,
            Err(_) => panic!("the backend fell silent (activation never finished)"),
        };
        eprintln!("[wire-in] {}", raw.trim());
        raw
    };

    // 1. The handshake: the bootstrap installs the shim, the entry registers the provider,
    //    and activation settles.
    let handshake;
    loop {
        let line = read_line();
        let Ok(wire) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
            let id = wire["id"].as_u64().unwrap_or_default();
            let inner = wire["params"]["method"].as_str().unwrap_or_default();
            requests_tx
                .send(ggs_proto::response(id, Ok(answer_host_request(inner))))
                .unwrap();
            continue;
        }
        if wire["id"].as_u64() == Some(next_id) {
            handshake = wire;
            break;
        }
    }
    assert_eq!(
        handshake["result"]["protocolVersion"], "ggs-ext/1",
        "{handshake:?}"
    );

    // 2. The host's provide call: the registered provider's text crosses whole.
    next_id += 1;
    let requested = next_id;
    requests_tx
        .send(ggs_proto::request(
            requested,
            "docProvider.provide",
            json!({ "args": [{ "scheme": "ggsfix", "path": "x", "fsPath": "x" }] }),
        ))
        .unwrap();
    let answered;
    loop {
        let line = read_line();
        let Ok(wire) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
            let id = wire["id"].as_u64().unwrap_or_default();
            requests_tx
                .send(ggs_proto::response(id, Ok(Value::Null)))
                .unwrap();
            continue;
        }
        if wire["id"].as_u64() == Some(requested) {
            answered = Some(wire);
            break;
        }
    }
    let answer = answered.unwrap();
    assert_eq!(
        answer["result"],
        json!("CONTENT:x"),
        "the provider's text crosses whole"
    );
    // EOF by hangup, not by the reader's 60 s idle timeout.
    drop(requests_tx);
    let _ = serve.join();
}

/// A package reading its own provider-scheme document (claude-code's chat opening a tool
/// output: `openTextDocument` then `showTextDocument` on its `_claude_vscode_fs_readonly`
/// Uri) never crosses the host bridge for the text. The ggs-node bridge parks the one JS
/// thread inside every host request until its answer crosses back, and the workbench's
/// answer for `docProvider.read` is a `docProvider.provide` call back into this same
/// process - a request that can only run on the parked thread (the `vscode.diff`
/// reentry deadlock class). The local read breaks the circle: the text comes from this
/// side's own registration, and the tab open rides `workspace.openContentTab` with the
/// text in its arguments, which the host answers without calling back.
#[test]
fn an_own_scheme_read_opens_the_content_tab_without_the_host_round_trip() {
    // The shim file the bootstrap evaluates for a frame program (the dev layout prepare
    // writes); a CI checkout without a built shim skips this suite.
    let shim = std::env::var("GGS_VSCODE_SHIM")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("../target/studio/vscode-shim.cjs"));
    if !shim.is_file() {
        eprintln!("skipping: no vscode-shim.cjs built");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"chatview","publisher":"acme","version":"1.0.0","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
const vscode = require('vscode');
vscode.workspace.registerTextDocumentContentProvider('chatout', {
    provideTextDocumentContent(uri) { return 'the tool output\n'; }
});
vscode.commands.registerCommand('chat.openOutput', async () => {
    const uri = vscode.Uri.from({ scheme: 'chatout', path: '/temp/readonly/Bash tool output (ab12cd)' });
    const doc = await vscode.workspace.openTextDocument(uri);
    await vscode.window.showTextDocument(doc, { preview: true });
    return doc.getText();
});
"#,
            ),
        ],
    )
    .join("main.js");

    let (requests_tx, requests_rx) = std::sync::mpsc::channel::<String>();
    let (output_tx, output_rx) = std::sync::mpsc::channel::<String>();
    let serve = std::thread::spawn(move || {
        ggs_node::serve_on(
            entry,
            ChannelReader::from(requests_rx),
            ChannelWriter(output_tx),
        );
    });

    let mut next_id = 1u64;
    requests_tx
        .send(ggs_proto::request(
            next_id,
            "initialize",
            json!({
                "protocolVersion": "ggs-ext/1",
                "extensionId": "acme.chatview",
                "extensionPath": tmp.path().join("pkg").display().to_string(),
                "workspaceFolders": [],
            }),
        ))
        .unwrap();

    let mut opened_tab: Option<Value> = None;
    let read_line = || -> String {
        let raw = match output_rx.recv_timeout(std::time::Duration::from_secs(60)) {
            Ok(line) => line,
            Err(_) => panic!("the backend fell silent (the flow never finished)"),
        };
        eprintln!("[wire-in] {}", raw.trim());
        raw
    };
    // Every `ggs.hostRequest` the flow crosses is answered here - and `docProvider.read`
    // never may be among them: the workbench's answer for it is a call back into this
    // same parked JS thread.
    let answer_host_request = |wire: &Value,
                               opened_tab: &mut Option<Value>|
     -> Result<Value, String> {
        let inner = wire["params"]["method"].as_str().unwrap_or_default();
        assert_ne!(
            inner, "docProvider.read",
            "an own-scheme read must be answered by this side's own registration, not the host round-trip whose answer reenters the parked JS thread"
        );
        match inner {
            "host.env" => Ok(json!({
                "settings": {},
                "language": "en",
                "appVersion": "0.1.5-test",
                "themeKind": 2,
                "state": { "global": {}, "workspace": {} }
            })),
            "workspace.openContentTab" => {
                *opened_tab = Some(wire["params"]["args"].clone());
                Ok(Value::Null)
            }
            _ => Ok(Value::Null),
        }
    };

    // 1. The handshake: the bootstrap installs the shim, the entry registers the provider
    //    and the command, and activation settles.
    loop {
        let line = read_line();
        let Ok(wire) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
            let id = wire["id"].as_u64().unwrap_or_default();
            let answer = answer_host_request(&wire, &mut opened_tab);
            requests_tx.send(ggs_proto::response(id, answer)).unwrap();
            continue;
        }
        if wire["id"].as_u64() == Some(next_id) {
            assert_eq!(wire["result"]["protocolVersion"], "ggs-ext/1", "{wire:?}");
            break;
        }
    }

    // 2. The click's flow: the command opens the package's own provider scheme and shows
    //    it - locally read, and the tab request carries the text and the beside
    //    placement in its arguments.
    next_id += 1;
    let clicked = next_id;
    requests_tx
        .send(ggs_proto::request(
            clicked,
            "runCommand",
            json!({ "command": "chat.openOutput", "args": [] }),
        ))
        .unwrap();
    let command_answer = loop {
        let line = read_line();
        let Ok(wire) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
            let id = wire["id"].as_u64().unwrap_or_default();
            let answer = answer_host_request(&wire, &mut opened_tab);
            requests_tx.send(ggs_proto::response(id, answer)).unwrap();
            continue;
        }
        if wire["id"].as_u64() == Some(clicked) {
            break wire["error"]["message"]
                .as_str()
                .map(str::to_owned)
                .map(Err)
                .unwrap_or(Ok(wire.get("result").cloned().unwrap_or(Value::Null)));
        }
    };
    assert_eq!(
        command_answer,
        Ok(json!("the tool output\n")),
        "the document was read from this side's own registration"
    );
    assert_eq!(
        opened_tab,
        Some(json!([
            "Bash tool output (ab12cd)",
            "/temp/readonly/Bash tool output (ab12cd)",
            "the tool output\n",
            "beside"
        ])),
        "the content tab carries the provider's text and the beside placement"
    );
    // EOF by hangup, not by the reader's 60 s idle timeout.
    drop(requests_tx);
    let _ = serve.join();
}

/// The handshake no longer waits out a frame program's activation (a multi-megabyte
/// bundle's parse-and-compile is seconds on the interpreter): `initialize` answers the
/// moment the protocol loop can, the activation runs as the next job on the same JS
/// thread, and every request that arrives meanwhile orders behind it. The entry's
/// activation here parks on a `commands.execute` host request the test holds — the
/// handshake must cross while the activation is parked (it cannot settle before the held
/// answer), a command sent during the park stays unanswered, and it answers the moment
/// the release lets the activation register its handler.
#[test]
fn the_handshake_answers_before_the_frame_programs_activation_settles() {
    // The shim file the activation job evaluates for a frame program (the dev layout
    // prepare writes); a CI checkout without a built shim skips this suite.
    let shim = std::env::var("GGS_VSCODE_SHIM")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("../target/studio/vscode-shim.cjs"));
    if !shim.is_file() {
        eprintln!("skipping: no vscode-shim.cjs built");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"hold","publisher":"acme","version":"1.0.0","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
const vscode = require('vscode');
module.exports.activate = function () {
    return vscode.commands.executeCommand('probe.hold').then(() => {
        vscode.commands.registerCommand('probe.ready', () => 'READY');
    });
};
"#,
            ),
        ],
    )
    .join("main.js");

    let (requests_tx, requests_rx) = std::sync::mpsc::channel::<String>();
    let (output_tx, output_rx) = std::sync::mpsc::channel::<String>();
    let serve = std::thread::spawn(move || {
        ggs_node::serve_on(
            entry,
            ChannelReader::from(requests_rx),
            ChannelWriter(output_tx),
        );
    });

    let mut next_id = 1u64;
    requests_tx
        .send(ggs_proto::request(
            next_id,
            "initialize",
            json!({
                "protocolVersion": "ggs-ext/1",
                "extensionId": "acme.hold",
                "extensionPath": tmp.path().join("pkg").display().to_string(),
                "workspaceFolders": [],
            }),
        ))
        .unwrap();

    let read_line = || -> String {
        match output_rx.recv_timeout(std::time::Duration::from_secs(60)) {
            Ok(line) => line,
            Err(_) => panic!("the backend fell silent (the held activation never finished)"),
        }
    };

    // Phase 1 — the handshake crosses BEFORE the activation can settle: the entry's
    // activation is parked on the probe.hold request this test holds unanswered until
    // phase 4, so a handshake-blocking activation could never have answered here.
    let handshake;
    loop {
        let line = read_line();
        let Ok(wire) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
            let id = wire["id"].as_u64().unwrap_or_default();
            let answer = match wire["params"]["method"].as_str().unwrap_or_default() {
                "host.env" => json!({
                    "settings": {},
                    "language": "en",
                    "state": { "global": {}, "workspace": {} }
                }),
                _ => Value::Null,
            };
            requests_tx
                .send(ggs_proto::response(id, Ok(answer)))
                .unwrap();
            continue;
        }
        if wire["id"].as_u64() == Some(next_id) {
            handshake = wire;
            break;
        }
    }
    assert_eq!(
        handshake["result"]["protocolVersion"], "ggs-ext/1",
        "the handshake answered while the activation was still parked: {handshake:?}"
    );

    // Phase 2 — the parked activation announces itself: the probe.hold host request
    // arrives (the activation job runs), and this test is what holds it.
    let held;
    loop {
        let line = read_line();
        let Ok(wire) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
            let id = wire["id"].as_u64().unwrap_or_default();
            let inner = wire["params"]["method"].as_str().unwrap_or_default();
            if inner == "commands.execute"
                && wire["params"]["args"][0].as_str() == Some("probe.hold")
            {
                held = id;
                break;
            }
            requests_tx
                .send(ggs_proto::response(id, Ok(Value::Null)))
                .unwrap();
            continue;
        }
    }

    // A command dispatched during the park: it queues behind the activation job and must
    // not answer until the release registers its handler.
    next_id += 1;
    let ready_id = next_id;
    requests_tx
        .send(ggs_proto::request(
            ready_id,
            "runCommand",
            json!({ "command": "probe.ready", "args": [] }),
        ))
        .unwrap();
    // Silence while parked is the expected outcome; any line that does cross must not be
    // the queued command's answer.
    if let Ok(line) = output_rx.recv_timeout(std::time::Duration::from_millis(500)) {
        let wire: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        assert_ne!(
            wire["id"].as_u64(),
            Some(ready_id),
            "the command answered before the activation settled: {wire:?}"
        );
    }

    // The release: the activation settles, registers probe.ready, and the queued command
    // answers through it.
    requests_tx
        .send(ggs_proto::response(held, Ok(Value::Null)))
        .unwrap();
    let answered;
    loop {
        let line = read_line();
        let Ok(wire) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
            let id = wire["id"].as_u64().unwrap_or_default();
            requests_tx
                .send(ggs_proto::response(id, Ok(Value::Null)))
                .unwrap();
            continue;
        }
        if wire["id"].as_u64() == Some(ready_id) {
            answered = wire;
            break;
        }
    }
    assert_eq!(
        answered["result"],
        json!("READY"),
        "the queued command ran through the handler the release registered"
    );
    // EOF by hangup, not by the reader's 60 s idle timeout.
    drop(requests_tx);
    let _ = serve.join();
}

#[test]
fn a_package_main_answers_commands_through_ggs_on_request() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "main.js",
                r#"
const fs = require('fs');
const path = require('path');
ggs.onRequest((command, args) => {
    if (command === 'ping') return { pong: true, args };
    if (command === 'readSelf') {
        return { text: fs.readFileSync(path.join(__dirname, 'data.txt'), 'utf8') };
    }
    if (command === 'timer') {
        return new Promise((resolve) => setTimeout(() => resolve({ ticked: true }), 10));
    }
    if (command === 'async') return Promise.resolve({ later: true });
    if (command === 'dateLocale') {
        // Boa leaves Date's toLocale* family unimplemented; the prelude replaces each with
        // the shape of its non-locale sibling. A package formatting timestamps (git-graph-rs's
        // commit search) must get a string, never the native `Function Unimplemented` throw.
        return {
            full: new Date(1790394575000).toLocaleString(),
            date: new Date(1790394575000).toLocaleDateString(),
            time: new Date(1790394575000).toLocaleTimeString()
        };
    }
    return { unknown: command };
});
"#,
            ),
            ("data.txt", "from the package's own file"),
        ],
    )
    .join("main.js");

    let answers = serve(
        entry,
        &[
            initialize(),
            run_command("ping", json!([7])),
            run_command("readSelf", json!([])),
            run_command("timer", json!([])),
            run_command("async", json!([])),
            run_command("dateLocale", json!([])),
            run_command("nobody", json!([])),
        ],
    );
    assert_eq!(answers.len(), 7, "{answers:?}");
    let handshake = answers[0].as_ref().unwrap();
    assert_eq!(handshake["protocolVersion"], "ggs-ext/1");
    assert_eq!(handshake["capabilities"]["commands"], json!([]));
    assert_eq!(answers[1].as_ref().unwrap()["pong"], json!(true));
    assert_eq!(answers[1].as_ref().unwrap()["args"], json!([7]));
    assert_eq!(
        answers[2].as_ref().unwrap()["text"],
        json!("from the package's own file")
    );
    // A promise settled by a timer: the runtime pumped microtasks and timers to answer.
    assert_eq!(answers[3].as_ref().unwrap()["ticked"], json!(true));
    assert_eq!(answers[4].as_ref().unwrap()["later"], json!(true));
    let locale = answers[5].as_ref().unwrap();
    for key in ["full", "date", "time"] {
        let text = locale[key]
            .as_str()
            .unwrap_or_else(|| panic!("{key} is not a string"));
        assert!(
            text.chars().any(|c| c.is_ascii_digit()) && !text.contains("Unimplemented"),
            "the {key} locale shape must be a real timestamp: {text}"
        );
    }
    assert_eq!(answers[6].as_ref().unwrap()["unknown"], json!("nobody"));
}

/// The module bytecode cache's write half (restored 2026-10-28): the 2026-10-01
/// panic-fallback restructure folded the module compile into a closure for the
/// all-escaping retry and dropped the cache write the straight-line flow used to make,
/// while the read path stayed — every bundle re-parsed and re-compiled on every backend
/// start since (only the prelude and the vscode shim still cached). One activation
/// writes the entry's compiled blob under the cache root the test points at, and a
/// second activation of the same package answers the same command from it.
#[test]
fn a_module_compiles_once_and_caches_across_backend_starts() {
    let root = std::env::temp_dir().join(format!("ggs-module-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::env::set_var("GGS_BYTECODE_CACHE", &root);
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"cached","publisher":"acme","version":"1.0.0","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
let n = 0;
for (let i = 0; i < 4; i++) n += i * 3; // the register-local shapes the walls guard
ggs.onRequest((command) => ({ answer: command + ':' + n }));
"#,
            ),
        ],
    )
    .join("main.js");
    let requests = || vec![initialize(), run_command("probe", json!([]))];
    let first = serve(entry.clone(), &requests());
    let result = first[1]
        .clone()
        .expect("the first (compiling) start answers");
    assert_eq!(result["answer"], "probe:18");
    let blobs = std::fs::read_dir(&root)
        .expect("the cache root lists")
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "gcbc"))
        .count();
    assert!(blobs >= 1, "the entry's compiled blob was written");
    let second = serve(entry, &requests());
    let result = second[1]
        .clone()
        .expect("the second start (cache hit) answers");
    assert_eq!(result["answer"], "probe:18");
    std::env::remove_var("GGS_BYTECODE_CACHE");
    let _ = std::fs::remove_dir_all(&root);
}

/// The interactive host requests (a `showInformationMessage`, a quick pick) must not hold
/// the one JS thread: the shim's `request` surface rides `__ggsHostRequestAsync`, whose
/// answer settles a promise from the run loop, so a message box left unanswered only
/// pends ITS OWN caller — every other command keeps answering. Before the async native,
/// the sync bridge blocked the JS thread on the box for the full host-request cap, and
/// git-graph-rs's standing version toast queued every later command of the backend out.
#[test]
fn a_message_box_does_not_hold_the_js_thread() {
    // The shim file the frame program evaluates; a checkout without a built shim skips.
    let shim = std::env::var("GGS_VSCODE_SHIM")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("../target/studio/vscode-shim.cjs"));
    if !shim.is_file() {
        eprintln!("skipping: no vscode-shim.cjs built");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"boxed","publisher":"acme","version":"1.0.0","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
const vscode = require('vscode');
ggs.onRequest((command) => {
    if (command === 'box') {
        return vscode.window.showInformationMessage('stuck?', 'Yes', 'No').then((pick) => ('picked:' + pick));
    }
    if (command === 'ping') return 'pong';
    return null;
});
"#,
            ),
        ],
    )
    .join("main.js");

    let (requests_tx, requests_rx) = std::sync::mpsc::channel::<String>();
    let (output_tx, output_rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        ggs_node::serve_on(
            entry,
            ChannelReader::from(requests_rx),
            ChannelWriter(output_tx),
        );
    });
    let read_line =
        |timeout: std::time::Duration| -> Option<String> { output_rx.recv_timeout(timeout).ok() };
    // The held notify ask's id, read by the answerer and asserted by the test.
    let mut notify_id: Option<u64> = None;
    // Answer every host ask EXCEPT the notify one, which the test holds open.
    fn answer_host(
        line: &str,
        notify_id: &mut Option<u64>,
        requests_tx: &std::sync::mpsc::Sender<String>,
    ) -> bool {
        let Ok(wire) = serde_json::from_str::<Value>(line) else {
            return false;
        };
        if wire.get("method").and_then(Value::as_str) != Some("ggs.hostRequest") {
            return false;
        }
        let id = wire["id"].as_u64().unwrap_or_default();
        let inner = wire["params"]["method"].as_str().unwrap_or_default();
        if inner == "notify" {
            if notify_id.is_none() {
                *notify_id = Some(id);
            }
            return true; // held: the box stays open
        }
        let answer = if inner == "host.env" {
            json!({ "settings": {}, "language": "en", "state": { "global": {}, "workspace": {} } })
        } else {
            Value::Null
        };
        requests_tx
            .send(ggs_proto::response(id, Ok(answer)))
            .unwrap();
        true
    }

    let mut next_id = 1u64;
    let send = |id: u64, method: &str, params: Value| {
        requests_tx
            .send(ggs_proto::request(id, method, params))
            .unwrap();
    };

    send(
        next_id,
        "initialize",
        json!({
            "protocolVersion": "ggs-ext/1",
            "extensionId": "acme.boxed",
            "extensionPath": tmp.path().join("pkg").display().to_string(),
            "workspaceFolders": [],
        }),
    );
    loop {
        let Some(line) = read_line(std::time::Duration::from_secs(60)) else {
            panic!("the backend fell silent before the handshake");
        };
        if answer_host(&line, &mut notify_id, &requests_tx) {
            continue;
        }
        if serde_json::from_str::<Value>(&line)
            .ok()
            .and_then(|w| w["id"].as_u64())
            == Some(next_id)
        {
            break;
        }
    }

    // The message box: its notify host ask is held unanswered, and the box command's own
    // answer must NOT have crossed (it awaits the pick).
    next_id += 1;
    send(
        next_id,
        "runCommand",
        json!({ "command": "box", "args": [] }),
    );
    let mut box_answer = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline && notify_id.is_none() {
        if let Some(line) = read_line(std::time::Duration::from_secs(1)) {
            if answer_host(&line, &mut notify_id, &requests_tx) {
                continue;
            }
            if serde_json::from_str::<Value>(&line)
                .ok()
                .and_then(|w| w["id"].as_u64())
                == Some(next_id)
            {
                box_answer = Some(line);
                break;
            }
        }
    }
    assert!(notify_id.is_some(), "the message box crossed as a host ask");
    assert!(
        box_answer.is_none(),
        "the box command did not finish while its box was open"
    );

    // The proof: with the box still unanswered, ANOTHER command answers promptly — the JS
    // thread never stopped serving.
    next_id += 1;
    send(
        next_id,
        "runCommand",
        json!({ "command": "ping", "args": [] }),
    );
    let mut ping_answer = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline && ping_answer.is_none() {
        let Some(line) = read_line(std::time::Duration::from_secs(1)) else {
            continue;
        };
        if answer_host(&line, &mut notify_id, &requests_tx) {
            continue;
        }
        if serde_json::from_str::<Value>(&line)
            .ok()
            .and_then(|w| w["id"].as_u64())
            == Some(next_id)
        {
            ping_answer = Some(line);
        }
    }
    let ping = ping_answer.unwrap_or_else(|| {
        panic!("ping answered while the box was open — the JS thread is not held")
    });
    assert!(
        serde_json::from_str::<Value>(&ping).unwrap()["result"] == "pong",
        "ping's answer: {ping}"
    );

    // And the held box, answered late, settles its own caller with the chosen item — the
    // promise the async request handed out resolved from the run loop.
    requests_tx
        .send(ggs_proto::response(notify_id.unwrap(), Ok(json!("Yes"))))
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut late = None;
    while std::time::Instant::now() < deadline && late.is_none() {
        let Some(line) = read_line(std::time::Duration::from_secs(1)) else {
            continue;
        };
        if answer_host(&line, &mut notify_id, &requests_tx) {
            continue;
        }
        if serde_json::from_str::<Value>(&line)
            .ok()
            .and_then(|w| w["id"].as_u64())
            == Some(2)
        {
            late = Some(line);
        }
    }
    let late = late.unwrap_or_else(|| panic!("the box command finished once its box was answered"));
    assert!(
        serde_json::from_str::<Value>(&late).unwrap()["result"] == "picked:Yes",
        "the late answer carried the chosen item: {late}"
    );
}

#[test]
fn os_network_interfaces_list_the_lans_addresses() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
const os = require('os');
const groups = os.networkInterfaces();
const flat = [];
for (const name of Object.keys(groups)) for (const entry of groups[name]) flat.push(entry);
ggs.onRequest((command) => {
    if (command !== 'report') return { unknown: command };
    return {
        groups: Object.keys(groups).length,
        records: flat.length,
        // Node's field set on every record (the pairing QR reads address/family/internal).
        everyRecordNodeShaped: flat.every((e) =>
            typeof e.address === 'string' &&
            (e.family === 'IPv4' || e.family === 'IPv6') &&
            typeof e.netmask === 'string' &&
            typeof e.internal === 'boolean' &&
            typeof e.cidr === 'string' && e.cidr.includes('/')),
        hasLoopback: flat.some((e) => e.internal === true && (e.address === '127.0.0.1' || e.address === '::1'))
    };
});
"#,
        )],
    )
    .join("main.js");

    let answers = serve(entry, &[initialize(), run_command("report", json!([]))]);
    assert_eq!(answers.len(), 2, "{answers:?}");
    let report = answers[1].as_ref().unwrap();
    assert!(
        report["groups"].as_u64().unwrap_or(0) >= 1,
        "at least one interface group: {report}"
    );
    assert_eq!(report["everyRecordNodeShaped"], json!(true), "{report}");
    assert_eq!(
        report["hasLoopback"],
        json!(true),
        "loopback present and marked internal: {report}"
    );
}

#[test]
fn an_entry_dispatch_export_answers_without_a_registered_handler() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            "module.exports.dispatch = (command, message) => ({ command, message });",
        )],
    )
    .join("main.js");
    let answers = serve(
        entry,
        &[initialize(), run_command("hello", json!([{ "x": 1 }]))],
    );
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert_eq!(
        answers[1].as_ref().unwrap(),
        &json!({ "command": "hello", "message": { "x": 1 } })
    );
}

#[test]
fn a_manifest_launcher_answers_open_page_through_the_runtime() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            ("main.js", "ggs.onRequest(() => ({ never: true }));"),
            (
                "manifest.json",
                r#"{"activitybar":{"command":"acme.js-demo.view","page":"view"}}"#,
            ),
        ],
    )
    .join("main.js");
    let answers = serve(
        entry,
        &[
            initialize(),
            run_command("acme.js-demo.view", json!([{ "repo": "/somewhere" }])),
        ],
    );
    assert_eq!(answers.len(), 2, "{answers:?}");
    let handshake = answers[0].as_ref().unwrap();
    assert_eq!(
        handshake["capabilities"]["commands"],
        json!(["acme.js-demo.view"])
    );
    assert_eq!(
        answers[1].as_ref().unwrap(),
        &json!({ "openPage": "view", "params": { "repo": "/somewhere" } })
    );
}

/// The engine `.node` of the git-graph-rs layout: the submodule's own prebuilt first, then
/// an installed package's. `None` when neither is on the machine (the test skips).
fn engine_node() -> Option<PathBuf> {
    let submodule = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../vscode-git-graph-rs/native/win32-x64-msvc/git-graph.node");
    if cfg!(windows) && submodule.is_file() {
        return Some(submodule);
    }
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()?;
    let platform = if cfg!(windows) {
        "win32-x64-msvc"
    } else if cfg!(target_os = "macos") {
        "darwin-arm64"
    } else {
        "linux-x64-gnu"
    };
    std::fs::read_dir(PathBuf::from(home).join(".ggs/extensions"))
        .ok()?
        .flatten()
        .map(|entry| {
            entry
                .path()
                .join("native")
                .join(platform)
                .join("git-graph.node")
        })
        .find(|candidate| candidate.is_file())
}

/// A NAPI addon under ggs-node: the package's JS requires the engine `.node` by absolute
/// path (git-graph-rs's own `loadAddon` shape), the addon registers against the N-API
/// host, and its async exports settle through the threadsafe-function drain while the
/// runtime answers `runCommand` — a sync export, an async one, and an in-band rejection.
#[test]
fn a_napi_addon_loads_and_answers_under_ggs_node() {
    let Some(engine) = engine_node() else {
        eprintln!("skipping: no git-graph engine .node on this machine");
        return;
    };
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let tmp = tempfile::tempdir().unwrap();
    let main = format!(
        r#"
const addon = require({engine});
// The engine's open export: `openRepository` before 1.1.0, `open` since (the 1.1.0
// binding is napi-rs AsyncTask-based — its settle rides the host's async-work drain).
const openRepository = addon.openRepository || addon.open;
ggs.onRequest((command) => {{
    if (command === 'version') return {{ version: addon.engineVersion() }};
    if (command === 'open') return openRepository({repo}).then((root) => ({{ root }}));
    if (command === 'request') {{
        // The dev fixture's generic dispatch surface; a marketplace engine build carries
        // named exports only, and the async settle is `open`'s and `reject`'s to prove.
        if (typeof addon.request !== 'function') return {{ skipped: true }};
        return addon.request('', JSON.stringify({{ method: 'engineVersion', params: {{}} }}))
            .then((answer) => ({{ answer }}));
    }}
    if (command === 'reject') {{
        // The two engines' failure shapes: 1.0 rejected the promise, 1.1 resolves the
        // error envelope `{{\"error\":{{...}}}}` (the request seam never rejects).
        return openRepository({missing}).then(
            (answer) => ({{ rejected: String(answer).includes('error'), message: String(answer) }}),
            (error) => ({{ rejected: true, message: String(error && error.message) }}));
    }}
    return null;
}});
"#,
        engine = serde_json::to_string(&engine.to_string_lossy()).unwrap(),
        repo = serde_json::to_string(&repo.to_string_lossy()).unwrap(),
        missing = serde_json::to_string(&tmp.path().join("not-a-repo").to_string_lossy()).unwrap(),
    );
    let entry = make_package(tmp.path(), &[("main.js", &main)]).join("main.js");
    let answers = serve(
        entry,
        &[
            initialize(),
            run_command("version", json!([])),
            run_command("request", json!([])),
            run_command("open", json!([])),
            run_command("reject", json!([])),
        ],
    );
    assert_eq!(answers.len(), 5, "{answers:?}");
    let version = answers[1].as_ref().unwrap()["version"]
        .as_str()
        .unwrap_or("");
    assert!(
        version.starts_with("1."),
        "the sync export answered: {answers:?}"
    );
    let answer = answers[2].as_ref().unwrap();
    assert!(
        answer.get("skipped").is_some()
            || answer["answer"]
                .as_str()
                .is_some_and(|text| text.contains(version)),
        "the async request settled: {answers:?}"
    );
    let root = answers[3].as_ref().unwrap()["root"].as_str().unwrap_or("");
    assert!(
        !root.is_empty(),
        "openRepository resolved the repository root: {answers:?}"
    );
    assert_eq!(
        answers[4].as_ref().unwrap()["rejected"],
        json!(true),
        "a non-repository rejects the promise: {answers:?}"
    );
}

/* ---------- the installed git-graph-rs extension, activated under ggs-node ---------- */

/// A reader the test feeds lines into (requests in, and the answers to the backend's own
/// `ggs.hostRequest`s) - blocking, line-granular.
struct ChannelReader {
    lines: std::sync::mpsc::Receiver<String>,
    buffer: Vec<u8>,
    position: usize,
}

impl ChannelReader {
    fn from(lines: std::sync::mpsc::Receiver<String>) -> Self {
        ChannelReader {
            lines,
            buffer: Vec::new(),
            position: 0,
        }
    }
}

impl std::io::Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        use std::io::BufRead as _;
        let available = self.fill_buf()?;
        let take = available.len().min(out.len());
        out[..take].copy_from_slice(&available[..take]);
        self.consume(take);
        Ok(take)
    }
}

impl std::io::BufRead for ChannelReader {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        while self.position >= self.buffer.len() {
            match self.lines.recv_timeout(std::time::Duration::from_secs(60)) {
                Ok(line) => {
                    self.buffer = format!("{line}\n").into_bytes();
                    self.position = 0;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WouldBlock,
                        "no more lines within 60 s",
                    ));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.buffer = Vec::new();
                    self.position = 0;
                    break;
                }
            }
        }
        Ok(&self.buffer[self.position..])
    }

    fn consume(&mut self, amount: usize) {
        self.position += amount;
    }
}

/// A writer that forwards every line to the test's channel.
struct ChannelWriter(std::sync::mpsc::Sender<String>);

impl std::io::Write for ChannelWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let text = String::from_utf8_lossy(bytes).into_owned();
        let _ = self.0.send(text);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The whole extension over the wire, the way the process host drives it: the `initialize`
/// handshake runs the frame-program bootstrap (the vscode shim installs, the entry
/// `require`s `vscode`, its `activate` settles), every `ggs.hostRequest` the activation
/// makes is answered, and a command registered by the activated extension answers -
/// `git-graph-rs.version`, whose CommandManager is constructed at the very end of
/// `activate`. The engine `.node` loads inside that activation (`require` of
/// `native/<platform>/git-graph.node` through this process's N-API host).
#[test]
fn the_installed_git_graph_extension_activates_under_ggs_node() {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap();
    let package = std::fs::read_dir(PathBuf::from(&home).join(".ggs/extensions"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("neophack.git-graph-rs"))
                && path.join("out/extension.js").is_file()
                && path.join("manifest.json").is_file()
        });
    let Some(package) = package else {
        eprintln!("skipping: no installed git-graph-rs package");
        return;
    };
    let shim = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/studio/vscode-shim.cjs");
    if !shim.is_file() {
        eprintln!("skipping: no compiled vscode shim at {}", shim.display());
        return;
    }
    std::env::set_var("GGS_VSCODE_SHIM", &shim);
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");

    let (requests_tx, requests_rx) = std::sync::mpsc::channel::<String>();
    let (output_tx, output_rx) = std::sync::mpsc::channel::<String>();
    let entry = package.join("out/extension.js");
    let serve = std::thread::spawn(move || {
        ggs_node::serve_on(
            entry,
            ChannelReader::from(requests_rx),
            ChannelWriter(output_tx),
        );
    });

    let mut next_id = 1u64;
    requests_tx
        .send(ggs_proto::request(
            next_id,
            "initialize",
            json!({
                "protocolVersion": "ggs-ext/1",
                "extensionId": "neophack.git-graph-rs",
                "extensionPath": package.display().to_string(),
                "workspaceFolders": [repo.display().to_string()],
            }),
        ))
        .unwrap();

    // The answers a workbench would give, minimal but shape-true. `host.env` feeds the
    // shim's context; everything else (window.*, workspace.*) answers null.
    let answer_host_request = |inner: &str| -> Value {
        match inner {
            "host.env" => json!({
                "settings": {},
                "language": "en",
                "appVersion": "0.1.5-test",
                "themeKind": 2,
                "state": { "global": {}, "workspace": {} }
            }),
            _ => Value::Null,
        }
    };
    let mut version_message = String::new();
    let read_line = || -> String {
        match output_rx.recv_timeout(std::time::Duration::from_secs(60)) {
            Ok(line) => {
                if std::env::var("GGS_TRACE_WIRE").is_ok() {
                    eprintln!("[wire] {line}");
                }
                line
            }
            Err(_) => panic!("the backend fell silent (activation never finished)"),
        }
    };

    // 1. The handshake - inside it, the whole frame-program bootstrap runs.
    let handshake;
    loop {
        let line = read_line();
        let Ok(wire) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
            let id = wire["id"].as_u64().unwrap_or_default();
            let inner = wire["params"]["method"].as_str().unwrap_or_default();
            requests_tx
                .send(ggs_proto::response(id, Ok(answer_host_request(inner))))
                .unwrap();
            continue;
        }
        if wire["id"].as_u64() == Some(next_id) {
            handshake = wire;
            break;
        }
    }
    assert_eq!(
        handshake["result"]["protocolVersion"], "ggs-ext/1",
        "{handshake:?}"
    );

    // 2. A command the activated extension registered - the CommandManager whose
    //    construction closes `activate`. Its answer proves the whole program ran.
    next_id += 1;
    let requested = next_id;
    requests_tx
        .send(ggs_proto::request(
            requested,
            "runCommand",
            json!({ "command": "git-graph-rs.version", "args": [] }),
        ))
        .unwrap();
    let mut answered = None;
    loop {
        // The extension's command wrapper does not return the handler's promise: the
        // command answers at once and the message follows once `version()`'s own async
        // reads settle, so the loop serves host requests until both have crossed.
        if answered.is_some() && !version_message.is_empty() {
            break;
        }
        let line = read_line();
        let Ok(wire) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
            let id = wire["id"].as_u64().unwrap_or_default();
            let inner = wire["params"]["method"].as_str().unwrap_or_default();
            if inner == "notify" || inner.starts_with("window.show") {
                // The version command's information message (`notify`, args [level, text,
                // items]) - the text names the version.
                let at = if inner == "notify" { 1 } else { 0 };
                if let Some(text) = wire["params"]["args"][at].as_str() {
                    version_message = text.to_owned();
                }
            }
            requests_tx
                .send(ggs_proto::response(id, Ok(answer_host_request(inner))))
                .unwrap();
            continue;
        }
        if wire["id"].as_u64() == Some(requested) {
            answered = Some(wire);
        }
    }
    let answered = answered.expect("the version command answered");
    assert!(
        answered.get("result").is_some(),
        "the activated extension answered git-graph-rs.version: {answered:?}"
    );
    assert!(
        !version_message.is_empty(),
        "the version message crossed as a host request"
    );
    eprintln!("version message: {version_message}");
    // The message is the activated program's own: its version line and the git it found
    // through a real child process (an empty version meant the pipe output was lost).
    assert!(
        version_message.contains("Git Graph RS:") && version_message.contains("Git: 2."),
        "{version_message}"
    );

    drop(requests_tx);
    let _ = serve.join();
}

/// The Node surfaces a real extension leans on, each one a bug git-graph-rs hit under
/// ggs-node: the callback `fs` API with Stats objects and `error.code`, fd reads and read
/// streams, `Buffer.from(ArrayBuffer)`, a child's stdout crossing before its exit (the
/// pipe data used to be dropped, reading `git --version` as empty), and a command result
/// carrying `undefined` members (Boa's own to_json panicked the JS thread on them).
#[test]
fn the_node_surfaces_extensions_use_behave_like_node() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "main.js",
                r#"
const fs = require('fs');
const path = require('path');
const cp = require('child_process');
const data = path.join(__dirname, 'data.txt');
ggs.onRequest(async (command) => {
    if (command === 'fs') {
        const stat = fs.statSync(data);
        const viaCallback = await new Promise((resolve) => fs.readFile(data, 'utf8', (error, text) => resolve(error ? 'ERR' : text)));
        const missing = await new Promise((resolve) => fs.stat(path.join(__dirname, 'nope'), (error) => resolve(error && error.code)));
        const rejected = await fs.promises.readFile(path.join(__dirname, 'nope')).catch((error) => error.code);
        const fd = fs.openSync(data);
        const head = Buffer.alloc(4);
        const read = fs.readSync(fd, head, 0, 4, 5);
        fs.closeSync(fd);
        const streamed = await new Promise((resolve) => {
            const chunks = [];
            fs.createReadStream(data, { highWaterMark: 3 }).on('data', (chunk) => chunks.push(chunk.toString())).on('end', () => resolve(chunks));
        });
        const realpath = await new Promise((resolve) => fs.realpath.native(data, (error, resolved) => resolve(!error && typeof resolved === 'string')));
        return { isFile: stat.isFile(), isDirectory: stat.isDirectory(), size: stat.size, viaCallback, missing, rejected, read, head: head.toString(), streamed, realpath };
    }
    if (command === 'transcript') {
        // claude-code's transcript probe (Yx0) and hardened append, verbatim in shape:
        // bigint lstat, open with O_* bits, the handle's stat identity, readline over the
        // handle's read stream, then an O_WRONLY|O_APPEND positional write.
        const c = fs.constants;
        const file = path.join(__dirname, 'session.jsonl');
        const before = await fs.promises.lstat(file, { bigint: true });
        const handle = await fs.promises.open(file, c.O_RDONLY | (c.O_NOFOLLOW ?? 0));
        const own = await handle.stat({ bigint: true });
        const lines = [];
        let verdict = 'none';
        const rl = require('readline').createInterface({ input: handle.createReadStream() });
        for await (const line of rl) {
            lines.push(line);
            if (line.includes('"type":"user"')) { verdict = 'has'; rl.close(); break; }
        }
        await handle.close();
        const appender = await fs.promises.open(file, c.O_WRONLY | c.O_APPEND);
        const size = (await appender.stat()).size;
        const { bytesWritten } = await appender.write(Buffer.from('{"type":"x"}\n'), 0, 13, size);
        await appender.close();
        const missing = await fs.promises.open(path.join(__dirname, 'nope'), c.O_RDONLY).catch((error) => error.code);
        // The bundler's lowered `using`: the helper resolves Symbol.dispose (or its registry
        // fallback) on an object literal written with the well-known symbol.
        const disposeKey = Symbol.dispose || Symbol.for('Symbol.dispose');
        const span = { [Symbol.dispose]() {} };
        const disposable = typeof span[disposeKey] === 'function' && typeof Symbol.asyncDispose === 'symbol';
        // readFile with no encoding answers a Buffer; the parser walks its bytes.
        const bytes = await fs.promises.readFile(file);
        const firstLine = bytes.toString('utf-8', 0, bytes.indexOf(10)).trim();
        // claude-code's atomic settings writer: readlink of a plain file (EINVAL), an
        // exclusive staged temp (EEXIST on a second 'wx'), handle chmod, rename over.
        const target = path.join(__dirname, 'settings.json');
        fs.writeFileSync(target, '{}');
        const notLink = await fs.promises.readlink(target).catch((error) => error.code);
        const staged = target + '.tmp.1';
        const temp = await fs.promises.open(staged, 'wx', 0o644);
        await temp.writeFile('{"model":"sonnet"}', { encoding: 'utf8' });
        await temp.chmod(0o644);
        await temp.sync();
        await temp.close();
        const exclusive = await fs.promises.writeFile(staged, 'x', { flag: 'wx' }).catch((error) => error.code);
        await fs.promises.rename(staged, target);
        const settings = JSON.parse(fs.readFileSync(target, 'utf8'));
        return {
            bigint: typeof before.size === 'bigint' && typeof own.ino === 'bigint',
            sameFile: own.dev === before.dev && own.ino === before.ino && own.isFile(),
            verdict,
            lines: lines.length,
            bytesWritten,
            tail: fs.readFileSync(file, 'utf8').split('\n').filter(Boolean).pop(),
            missing,
            quiet: fs.statSync(path.join(__dirname, 'nope'), { throwIfNoEntry: false }) === undefined,
            disposable,
            isBuffer: Buffer.isBuffer(bytes),
            firstLine,
            notLink,
            exclusive,
            model: settings.model,
            staged: fs.existsSync(staged)
        };
    }
    if (command === 'buffer') {
        const bytes = new Uint8Array([104, 105, 33]).buffer;
        const copied = Buffer.alloc(5);
        const written = Buffer.from('hi!').copy(copied, 1);
        return { whole: Buffer.from(bytes).toString(), sliced: Buffer.from(bytes, 1, 1).toString(), copied: copied.toString(), written };
    }
    if (command === 'child') {
        return new Promise((resolve) => {
            const events = [];
            const child = cp.spawn('git', ['--version']);
            child.stderr.resume();
            child.stdout.on('data', (chunk) => events.push('data:' + String(chunk).trim().slice(0, 11)));
            child.on('exit', (code) => events.push('exit:' + code));
            child.on('close', () => resolve(events));
        });
    }
    if (command === 'undefined') return { kept: 1, dropped: undefined, list: [undefined, 2] };
    return null;
});
"#,
            ),
            ("data.txt", "hello world"),
            (
                "session.jsonl",
                "{\"type\":\"summary\"}\r\n{\"type\":\"user\",\"n\":1}\n{\"type\":\"assistant\"}\n",
            ),
        ],
    )
    .join("main.js");
    let answers = serve(
        entry,
        &[
            initialize(),
            run_command("fs", json!([])),
            run_command("transcript", json!([])),
            run_command("buffer", json!([])),
            run_command("child", json!([])),
            run_command("undefined", json!([])),
        ],
    );
    let fs = answers[1].as_ref().expect("fs answered");
    assert_eq!(fs["isFile"], json!(true), "{fs}");
    assert_eq!(fs["isDirectory"], json!(false), "{fs}");
    assert_eq!(fs["size"], json!(11), "{fs}");
    assert_eq!(fs["viaCallback"], json!("hello world"), "{fs}");
    assert_eq!(fs["missing"], json!("ENOENT"), "{fs}");
    assert_eq!(fs["rejected"], json!("ENOENT"), "{fs}");
    assert_eq!(fs["read"], json!(4), "{fs}");
    assert_eq!(fs["head"], json!(" wor"), "{fs}");
    assert_eq!(fs["streamed"], json!(["hel", "lo ", "wor", "ld"]), "{fs}");
    assert_eq!(fs["realpath"], json!(true), "{fs}");
    let transcript = answers[2].as_ref().expect("transcript probe answered");
    assert_eq!(
        transcript,
        &json!({
            "bigint": true,
            "sameFile": true,
            "verdict": "has",
            "lines": 2,
            "bytesWritten": 13,
            "tail": "{\"type\":\"x\"}",
            "missing": "ENOENT",
            "quiet": true,
            "disposable": true,
            "isBuffer": true,
            "firstLine": "{\"type\":\"summary\"}",
            "notLink": "EINVAL",
            "exclusive": "EEXIST",
            "model": "sonnet",
            "staged": false
        }),
        "claude-code's transcript probe reads a session the way node.exe does"
    );
    let buffer = answers[3].as_ref().expect("buffer answered");
    assert_eq!(
        buffer,
        &json!({ "whole": "hi!", "sliced": "i", "copied": " hi! ", "written": 3 })
    );
    let child = answers[4].as_ref().expect("child answered");
    assert_eq!(
        child,
        &json!(["data:git version", "exit:0"]),
        "stdout crosses before the exit"
    );
    let undefined = answers[5]
        .as_ref()
        .expect("a result with undefined members answers");
    assert_eq!(undefined, &json!({ "kept": 1, "list": [null, 2] }));
}

/// ES modules load the way node.exe loads them: a `"type": "module"` entry with named and
/// default builtin imports (`node:` prefixed and bare), a CommonJS dependency imported
/// with its named exports, a package `exports` map answering `import` and `require` from
/// their own conditions, a `#` subpath import, a dynamic `import()` of a relative `.mjs`,
/// `import.meta.url`, top-level `await`, `createRequire`, and `require` of an ES module
/// answering its namespace.
#[test]
fn es_modules_load_the_way_node_loads_them() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r##"{ "type": "module", "imports": { "#util": "./lib/util.mjs" } }"##,
            ),
            (
                "main.js",
                r#"
import path, { join } from 'node:path';
import { EventEmitter } from 'events';
import assert from 'assert';
import { createRequire } from 'module';
import { fileURLToPath } from 'url';
import cjs, { answer } from './lib/cjs.cjs';
import dual from 'dual';
import { twice } from '#util';
import data from './data.json';
const waited = await new Promise((resolve) => setTimeout(() => resolve('tla'), 5));
const require = createRequire(import.meta.url);
const viaRequire = require('dual');
const esmViaRequire = require('./lib/util.mjs');
assert.ok(new EventEmitter());
ggs.onRequest(async (command) => {
    if (command !== 'esm') return null;
    const lazy = await import('./lib/lazy.mjs');
    return {
        joined: join('a', 'b') === path.join('a', 'b'),
        cjs: cjs.answer === answer && answer === 42,
        importCondition: dual,
        requireCondition: viaRequire.which,
        subpathImport: twice(4),
        json: data.name,
        tla: waited,
        lazy: lazy.default,
        metaUrl: import.meta.url.startsWith('file://') && fileURLToPath(import.meta.url).endsWith('main.js'),
        metaDirname: typeof import.meta.dirname === 'string',
        requireEsm: esmViaRequire.twice(5),
    };
});
"#,
            ),
            ("lib/cjs.cjs", "exports.answer = 42;"),
            ("lib/util.mjs", "export const twice = (n) => n * 2;"),
            ("lib/lazy.mjs", "export default 'lazy-loaded';"),
            ("data.json", r#"{ "name": "json-module" }"#),
            (
                "node_modules/dual/package.json",
                r#"{ "name": "dual", "exports": { ".": { "import": "./esm.mjs", "require": "./cjs.js" } } }"#,
            ),
            ("node_modules/dual/esm.mjs", "export default 'import';"),
            ("node_modules/dual/cjs.js", "exports.which = 'require';"),
        ],
    )
    .join("main.js");
    let answers = serve(entry, &[initialize(), run_command("esm", json!([]))]);
    let esm = answers[1].as_ref().expect("the ES-module entry answered");
    assert_eq!(
        esm,
        &json!({
            "joined": true,
            "cjs": true,
            "importCondition": "import",
            "requireCondition": "require",
            "subpathImport": 8,
            "json": "json-module",
            "tla": "tla",
            "lazy": "lazy-loaded",
            "metaUrl": true,
            "metaDirname": true,
            "requireEsm": 10,
        })
    );
}

/// The two compile semantics the claude-code bundle leans on, driven through the real
/// runtime (the prelude's compiler, the natives, the protocol loop): a class
/// constructor with default parameters instantiating cleanly, and a short-circuit
/// logical assignment on a non-lexical binding keeping its value across calls (the
/// esbuild helper shape — the vendored Boa fixes both).
#[test]
fn the_claude_code_bundle_semantics_run_under_the_runtime() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
var cache;
function remember($, value) {
    var holder = cache ??= new WeakMap;
    holder.set($);
    holder.set($, value);
    return holder.get($);
}
class Workspace { constructor(a = 1, b = 2) { this.a = a; this.b = b; } }
ggs.onRequest((command) => {
    if (command === 'logical') {
        remember({}, 'first');
        // The second call takes the ??= short circuit: the map already exists, and the
        // assignment must still yield it (the stale-locator bug made this undefined).
        return { second: remember({}, 'second') };
    }
    if (command === 'ctor') {
        const built = new Workspace(7, 8);
        return { a: built.a, b: built.b };
    }
    return null;
});
"#,
        )],
    )
    .join("main.js");
    let answers = serve(
        entry,
        &[
            initialize(),
            run_command("logical", json!([])),
            run_command("ctor", json!([])),
        ],
    );
    let logical = answers[1]
        .as_ref()
        .expect("the logical assignment answered");
    assert_eq!(logical, &json!({ "second": "second" }), "{logical}");
    let ctor = answers[2].as_ref().expect("the constructor answered");
    assert_eq!(ctor, &json!({ "a": 7, "b": 8 }), "{ctor}");
}

/// The core-library surfaces common npm packages lean on, beyond the ones the git-graph-rs
/// extension already pinned: the pre-class `EventEmitter.call(this)` + `util.inherits`
/// subclassing, `stream` piping through a Transform, `string_decoder` holding back a split
/// multi-byte character, the web globals (TextEncoder/TextDecoder, AbortController,
/// structuredClone, URL), `assert`, `path.posix`, a `url` path round trip and `readline`
/// over a stream.
#[test]
fn the_core_library_surfaces_common_packages_use_behave_like_node() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
const EventEmitter = require('events');
const util = require('util');
const { Readable, Transform, PassThrough, pipeline } = require('stream');
const { StringDecoder } = require('string_decoder');
const assert = require('assert');
const path = require('path');
const url = require('url');
const readline = require('readline');
function Legacy() { EventEmitter.call(this); }
util.inherits(Legacy, EventEmitter);
ggs.onRequest(async (command) => {
    if (command !== 'core') return null;
    const legacy = new Legacy();
    let heard = null;
    legacy.on('ping', (value) => { heard = value; });
    legacy.emit('ping', 'pong');
    const upper = new Transform({ transform(chunk, _enc, cb) { cb(null, String(chunk).toUpperCase()); } });
    const sink = new PassThrough();
    const collected = [];
    sink.on('data', (chunk) => collected.push(String(chunk)));
    await new Promise((resolve, reject) => pipeline(Readable.from(['ab', 'cd']), upper, sink, (error) => (error ? reject(error) : resolve())));
    const euro = Buffer.from('€');
    const decoder = new StringDecoder('utf8');
    const decoded = decoder.write(euro.subarray(0, 1)) + '|' + decoder.write(euro.subarray(1)) + decoder.end();
    const controller = new AbortController();
    let aborted = false;
    controller.signal.addEventListener('abort', () => { aborted = true; });
    controller.abort();
    const cloned = structuredClone({ at: new Map([['k', 1]]) });
    let assertion = null;
    try { assert.strictEqual(1, 2); } catch (error) { assertion = error.code; }
    const lines = [];
    const input = new PassThrough();
    const rl = readline.createInterface({ input });
    rl.on('line', (line) => lines.push(line));
    input.write('one\ntw');
    input.end('o\n');
    await new Promise((resolve) => rl.once('close', resolve));
    const file = path.join(__dirname, 'a b', 'c#d.txt');
    return {
        legacy: heard,
        superCtor: Legacy.super_ === EventEmitter,
        piped: collected.join(''),
        decoded,
        textCodec: new TextDecoder().decode(new TextEncoder().encode('héllo')),
        aborted: aborted && controller.signal.aborted,
        cloned: cloned.at instanceof Map && cloned.at.get('k') === 1,
        assertion,
        posixJoin: path.posix.join('a', 'b', '../c'),
        roundTrip: url.fileURLToPath(url.pathToFileURL(file)) === file,
        encoded: url.pathToFileURL(file).href.includes('a%20b/c%23d.txt'),
        globalUrl: new URL('../x/./y.mjs', 'file:///root/a/b.mjs').href,
        lines,
    };
});
"#,
        )],
    )
    .join("main.js");
    let answers = serve(entry, &[initialize(), run_command("core", json!([]))]);
    let core = answers[1].as_ref().expect("the core surfaces answered");
    assert_eq!(
        core,
        &json!({
            "legacy": "pong",
            "superCtor": true,
            "piped": "ABCD",
            "decoded": "|€",
            "textCodec": "héllo",
            "aborted": true,
            "cloned": true,
            "assertion": "ERR_ASSERTION",
            "posixJoin": "a/c",
            "roundTrip": true,
            "encoded": true,
            "globalUrl": "file:///root/x/y.mjs",
            "lines": ["one", "two"],
        })
    );
}

/// Real sockets under the runtime (builtins/net.rs + the prelude's net / http / fetch):
/// an http server on an ephemeral port answers a keep-alive `http.request`, a chunked
/// POST, a streamed `fetch` and a `net` client; an `Upgrade` request reaches the server's
/// `upgrade` listener with the raw socket, which then speaks both ways — the handshake
/// shape a WebSocket server (claude-code's IDE link, `ws`) builds on.
#[test]
fn sockets_http_and_fetch_work_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
const http = require('http');
const net = require('net');
ggs.onRequest(async (command) => {
    if (command !== 'net') return null;
    const server = http.createServer((req, res) => {
        let body = '';
        req.setEncoding('utf8');
        req.on('data', (chunk) => { body += chunk; });
        req.on('end', () => {
            if (req.url === '/stream') {
                res.writeHead(200, { 'content-type': 'text/plain' });
                res.write('one,');
                setTimeout(() => res.end('two'), 20);
                return;
            }
            res.setHeader('x-echo-method', req.method);
            res.end(JSON.stringify({ url: req.url, body, te: req.headers['transfer-encoding'] ?? null }));
        });
    });
    server.on('upgrade', (req, socket, head) => {
        socket.write('HTTP/1.1 101 Switching Protocols\r\nUpgrade: probe\r\nConnection: Upgrade\r\n\r\n');
        if (head.length) socket.write('head:' + head.toString());
        socket.on('data', (chunk) => socket.write('echo:' + chunk.toString()));
    });
    await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
    const port = server.address().port;
    const base = `http://127.0.0.1:${port}`;

    // 1. http.request, twice (the server keeps the connection alive between them).
    const get = (path) => new Promise((resolve, reject) => {
        http.get(`${base}${path}`, (res) => {
            let text = '';
            res.on('data', (chunk) => { text += chunk; });
            res.on('end', () => resolve({ status: res.statusCode, header: res.headers['x-echo-method'], text }));
        }).on('error', reject);
    });
    const first = await get('/a?x=1');
    const second = await get('/b');

    // 2. A POST with a body, through the client's own framing.
    const posted = await new Promise((resolve, reject) => {
        const req = http.request(`${base}/post`, { method: 'POST', headers: { 'content-type': 'text/plain' } }, (res) => {
            let text = '';
            res.on('data', (chunk) => { text += chunk; });
            res.on('end', () => resolve(JSON.parse(text)));
        });
        req.on('error', reject);
        req.write('hello ');
        req.end('world');
    });

    // 3. fetch, the body read as a stream and as text.
    const streamed = await fetch(`${base}/stream`);
    const reader = streamed.body.getReader();
    let streamedText = '';
    while (true) {
        const { value, done } = await reader.read();
        if (done) break;
        streamedText += Buffer.from(value).toString();
    }
    const fetched = await (await fetch(`${base}/f`, { method: 'PUT', body: 'payload' })).json();

    // 4. A raw client socket speaking an Upgrade, then both ways over the same socket.
    const upgraded = await new Promise((resolve, reject) => {
        const socket = net.connect(port, '127.0.0.1');
        let text = '';
        socket.on('error', reject);
        socket.on('connect', () => socket.write('GET /ws HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: probe\r\n\r\nearly'));
        socket.on('data', (chunk) => {
            text += chunk.toString();
            if (text.includes('head:early') && !text.includes('echo:')) socket.write('ping');
            if (text.includes('echo:ping')) {
                socket.end();
                resolve(text);
            }
        });
    });

    // 5. A refused connection is an error event, not a hang.
    const refused = await new Promise((resolve) => {
        const probe = net.createServer();
        probe.listen(0, '127.0.0.1', () => {
            const dead = probe.address().port;
            probe.close(() => {
                const socket = net.connect(dead, '127.0.0.1');
                socket.on('error', (error) => resolve(error.code));
            });
        });
    });

    await new Promise((resolve) => server.close(resolve));
    return {
        first, second, posted,
        streamedText, streamedStatus: streamed.status, fetched,
        upgraded: upgraded.startsWith('HTTP/1.1 101') && upgraded.includes('head:early') && upgraded.includes('echo:ping'),
        refused,
        listening: server.listening
    };
});
"#,
        )],
    )
    .join("main.js");

    let answers = serve(entry, &[initialize(), run_command("net", json!([]))]);
    let result = answers[1].as_ref().expect("the net command answers");
    assert_eq!(result["first"]["status"], json!(200), "{result}");
    assert_eq!(result["first"]["header"], json!("GET"));
    assert_eq!(
        serde_json::from_str::<Value>(result["first"]["text"].as_str().unwrap()).unwrap()["url"],
        json!("/a?x=1")
    );
    assert_eq!(result["second"]["status"], json!(200));
    assert_eq!(result["posted"]["body"], json!("hello world"), "{result}");
    assert_eq!(result["posted"]["url"], json!("/post"));
    assert_eq!(result["streamedStatus"], json!(200));
    assert_eq!(result["streamedText"], json!("one,two"));
    assert_eq!(result["fetched"]["body"], json!("payload"));
    assert_eq!(result["upgraded"], json!(true), "{result}");
    assert_eq!(result["refused"], json!("ECONNREFUSED"));
    assert_eq!(result["listening"], json!(false));
}

/// The prelude's Buffer against Node: the numeric read/write family (what `ws` frames
/// WebSocket traffic with), view-returning `slice`, base64url both ways (PKCE / JWT),
/// utf16le, string `indexOf`, case-insensitive encodings, `write`, and Node's bounds
/// error — every expected value below was produced by Node 24 running this same function.
#[test]
fn buffer_behaves_like_node() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
function bufferCase() {
    const b = Buffer.alloc(16);
    b.writeUInt16BE(0xABCD, 0);
    b.writeUInt32LE(0xDEADBEEF, 2);
    b.writeInt8(-2, 6);
    b.writeDoubleBE(1.5, 7);
    const wide = Buffer.alloc(8);
    wide.writeBigUInt64BE(2n ** 40n + 5n, 0);
    const v = Buffer.alloc(6);
    v.writeUIntBE(0x123456789A, 0, 5);
    const view = Buffer.from('hello world');
    view.slice(0, 5).fill('J');
    const u16 = Buffer.from('hé', 'utf16le');
    const crypto = require('crypto');
    return {
        hex: b.toString('hex'),
        r16: b.readUInt16BE(0), r32: b.readUInt32LE(2), r8: b.readInt8(6), rd: b.readDoubleBE(7),
        big: String(wide.readBigUInt64BE(0)), uint: v.readUIntBE(0, 5), intLE: Buffer.from([0xff, 0xff]).readIntLE(0, 2),
        view: view.toString(),
        b64url: Buffer.from([0xfb, 0xff, 0xfe]).toString('base64url'),
        b64urlBack: Buffer.from('-__-', 'base64url').toString('hex'),
        u16: u16.toString('hex'), u16back: u16.toString('utf16le'),
        indexOf: Buffer.from('abc\r\n\r\nxyz').indexOf('\r\n\r\n'),
        includes: Buffer.from('abcdef').includes(Buffer.from('cd')),
        upper: Buffer.from('hi', 'UTF8').toString('HEX'),
        cmp: Buffer.compare(Buffer.from('a'), Buffer.from('b')),
        pkce: crypto.createHash('sha256').update('verifier').digest('base64url'),
        write: (() => { const w = Buffer.alloc(4); return w.write('xyz', 1) + ':' + w.toString('hex'); })(),
        range: (() => { try { Buffer.alloc(2).readUInt32BE(0); return 'no throw'; } catch (e) { return e.code; } })()
    };
}
ggs.onRequest((command) => (command === 'buffer' ? bufferCase() : null));
"#,
        )],
    )
    .join("main.js");
    let answers = serve(entry, &[initialize(), run_command("buffer", json!([]))]);
    let expected: Value = serde_json::from_str(r#"{"hex":"abcdefbeaddefe3ff800000000000000","r16":43981,"r32":3735928559,"r8":-2,"rd":1.5,"big":"1099511627781","uint":78187493530,"intLE":-1,"view":"JJJJJ world","b64url":"-__-","b64urlBack":"fbfffe","u16":"6800e900","u16back":"hé","indexOf":3,"includes":true,"upper":"6869","cmp":-1,"pkce":"iMnq5o6zALKXGivsnlom_0F5_WYda32GHkxlV7mq7hQ","write":"3:0078797a","range":"ERR_BUFFER_OUT_OF_BOUNDS"}"#).unwrap();
    assert_eq!(answers[1].as_ref().unwrap(), &expected);
}

/// The Claude Remote extension's whole sealed wire rides the crypto shim: PBKDF2-SHA256
/// key derivation (checked against a published RFC test vector) and an AES-256-GCM
/// seal/open round trip with AAD, whose tag tampering and AAD substitution must both fail.
#[test]
fn crypto_pbkdf2_and_aes_gcm_behave_like_node() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
function cryptoCase() {
    const crypto = require('crypto');
    // the published PBKDF2-HMAC-SHA256 vector (password/salt, c=1, 32 bytes)
    const vector = crypto.pbkdf2Sync('password', Buffer.from('salt', 'utf8'), 1, 32, 'sha256').toString('hex');
    // the extension's own chain: 150k rounds over the pairing code, then a sealed envelope
    const key = crypto.pbkdf2Sync('ABCD-EFGH-JKMN-PQRS-TVWX-YZ01', Buffer.from('c2FsdA', 'base64url'), 150000, 32, 'sha256');
    const iv = Buffer.from('000102030405060708090a0b', 'hex');
    const aad = Buffer.from('cr2:req:abcdef123456', 'utf8');
    const cipher = crypto.createCipheriv('aes-256-gcm', key, iv);
    cipher.setAAD(aad);
    const sealed = Buffer.concat([cipher.update(Buffer.from('{"m":"hello"}', 'utf8')), cipher.final()]);
    const tag = cipher.getAuthTag();
    const open = (openAad, openTag) => {
        const d = crypto.createDecipheriv('aes-256-gcm', key, iv);
        d.setAAD(openAad);
        d.setAuthTag(openTag);
        return Buffer.concat([d.update(sealed), d.final()]).toString('utf8');
    };
    const flipped = Buffer.from(tag);
    flipped[0] = flipped[0] ^ 1;
    let tampered = 'no throw';
    try { open(aad, flipped); } catch (e) { tampered = 'threw'; }
    let wrongAad = 'no throw';
    try { open(Buffer.from('cr2:res:someone-else', 'utf8'), tag); } catch (e) { wrongAad = 'threw'; }
    return {
        vector,
        keyLen: key.length,
        opened: open(aad, tag),
        tampered,
        wrongAad,
        tagLen: tag.length,
        sealedEveryTime: (() => {
            const c2 = crypto.createCipheriv('aes-256-gcm', key, iv);
            c2.setAAD(aad);
            return Buffer.concat([c2.update(Buffer.from('{"m":"hello"}', 'utf8')), c2.final()]).toString('hex') === sealed.toString('hex');
        })()
    };
}
ggs.onRequest((command) => (command === 'crypto' ? cryptoCase() : null));
"#,
        )],
    )
    .join("main.js");
    let answers = serve(entry, &[initialize(), run_command("crypto", json!([]))]);
    let expected: Value = serde_json::from_str(
        r#"{"vector":"120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b","keyLen":32,"opened":"{\"m\":\"hello\"}","tampered":"threw","wrongAad":"threw","tagLen":16,"sealedEveryTime":true}"#,
    )
    .unwrap();
    assert_eq!(answers[1].as_ref().unwrap(), &expected);
}

/// `child_process` with Node's shapes: `spawn` answers a ChildProcess whose stdin is a
/// Writable (`.on("error")` included) and whose stdout is a Readable a `readline`
/// reads line by line; `spawn` / `exit` / `close` arrive in Node's order; a missing
/// program is an async ENOENT `error`, never a throw; `execFile` is asynchronous and
/// `util.promisify(execFile)` resolves `{ stdout, stderr }`; `execFileSync` throws on a
/// failed exit; and `Error.captureStackTrace` / `err.stack` carry real frames.
#[test]
fn child_processes_and_error_stacks_behave_like_node() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
const cp = require('child_process');
const readline = require('readline');
const util = require('util');
const node = process.platform === 'win32';
// A tiny line-echo program that exists on every OS: the platform shell.
const echoLines = node
    ? ['cmd.exe', ['/d', '/s', '/c', 'more']]
    : ['/bin/sh', ['-c', 'cat']];
ggs.onRequest(async (command) => {
    if (command !== 'cp') return null;
    const events = [];
    const child = cp.spawn(echoLines[0], echoLines[1]);
    child.on('spawn', () => events.push('spawn'));
    child.stdin.on('error', () => events.push('stdin-error'));
    const lines = [];
    const rl = readline.createInterface({ input: child.stdout });
    // Windows' `more` ends with a blank line (real Node reads the same); only content counts.
    rl.on('line', (line) => { if (line.trim()) lines.push(line.trim()); });
    const closed = new Promise((resolve) => child.on('close', (code) => { events.push('close'); resolve(code); }));
    child.on('exit', () => events.push('exit'));
    child.stdin.write('alpha\n');
    child.stdin.end('beta\n');
    const code = await closed;

    const missing = await new Promise((resolve) => {
        const ghost = cp.spawn('ggs-no-such-program-xyz', []);
        ghost.stdout.on('data', () => undefined);
        ghost.on('error', (error) => resolve(error.code));
    });

    let order = 'sync';
    const done = new Promise((resolve) => {
        const returned = cp.execFile(echoLines[0], node ? ['/d', '/s', '/c', 'echo exec-ok'] : ['-c', 'echo exec-ok'], (error, stdout) => resolve({ error, stdout: stdout.trim(), order, isChild: returned instanceof cp.ChildProcess }));
        order = 'async';
    });
    const execFile = await done;
    const promised = await util.promisify(cp.execFile)(echoLines[0], node ? ['/d', '/s', '/c', 'echo p-ok'] : ['-c', 'echo p-ok']);
    let syncThrow = null;
    try {
        cp.execFileSync(echoLines[0], node ? ['/d', '/s', '/c', 'exit 3'] : ['-c', 'exit 3']);
    } catch (error) {
        syncThrow = error.status;
    }

    class MyError extends Error {
        constructor(message) {
            super(message);
            this.name = 'MyError';
            Error.captureStackTrace(this, MyError);
        }
    }
    function thrower() { throw new MyError('boom'); }
    let captured = '';
    try { thrower(); } catch (error) { captured = error.stack; }
    let engine = '';
    try { null.x(); } catch (error) { engine = error.stack; }
    const plain = new Error('plain').stack;
    return {
        lines, code, events, missing, execFile: { ...execFile, error: execFile.error && String(execFile.error) },
        promised: promised.stdout.trim(), syncThrow,
        captured: captured.split('\n').slice(0, 2),
        engineHasFrames: /\n    at /.test(engine),
        engineHead: engine.split('\n')[0],
        plainHead: plain.split('\n')[0],
        plainHasFrames: /\n    at /.test(plain),
        limit: Error.stackTraceLimit
    };
});
"#,
        )],
    )
    .join("main.js");
    let answers = serve(entry, &[initialize(), run_command("cp", json!([]))]);
    let result = answers[1].as_ref().expect("the cp command answers");
    assert_eq!(result["lines"], json!(["alpha", "beta"]), "{result}");
    assert_eq!(result["code"], json!(0));
    assert_eq!(
        result["events"],
        json!(["spawn", "exit", "close"]),
        "{result}"
    );
    assert_eq!(result["missing"], json!("ENOENT"));
    assert_eq!(result["execFile"]["order"], json!("async"), "{result}");
    assert_eq!(result["execFile"]["stdout"], json!("exec-ok"));
    assert_eq!(result["execFile"]["isChild"], json!(true));
    assert_eq!(result["execFile"]["error"], Value::Null);
    assert_eq!(result["promised"], json!("p-ok"));
    assert_eq!(result["syncThrow"], json!(3));
    // captureStackTrace: the header uses the current name; the frames start at the
    // caller of the constructor (`thrower`), the constructor itself left out.
    assert_eq!(result["captured"][0], json!("MyError: boom"), "{result}");
    assert!(
        result["captured"][1]
            .as_str()
            .unwrap()
            .contains("at thrower"),
        "{result}"
    );
    assert_eq!(result["engineHasFrames"], json!(true), "{result}");
    assert!(
        result["engineHead"]
            .as_str()
            .unwrap()
            .starts_with("TypeError"),
        "{result}"
    );
    assert_eq!(result["plainHead"], json!("Error: plain"));
    assert_eq!(result["plainHasFrames"], json!(true), "{result}");
    assert_eq!(result["limit"], json!(10));
}

#[test]
fn an_esm_entry_with_a_use_before_its_declaration_still_activates() {
    // The register-local compile bakes a static TDZ throw into a binding use that lexically
    // precedes the binding's declaration — wrong whenever that use runs after
    // initialization, and real bundles (kimi-code's 8.8 MB entry) carry such sites. Both
    // shapes below are plain hoisting that node.exe answers; ggs-node must fall back to
    // the all-escaping compile instead of running a code image with the throw inside.
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"acme.esm-tdz","version":"1.0.0","type":"module","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
function outer() {
	const value = helper();
	function helper() { return 41 + 1; }
	return value;
}
const answered = outer() + ':' + announce();
function announce() { return 'announced'; }
ggs.onRequest((command) => {
	if (command === 'announce') return { said: answered };
	return { unknown: command };
});
"#,
            ),
        ],
    )
    .join("main.js");

    let answers = serve(entry, &[initialize(), run_command("announce", json!([]))]);
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert_eq!(answers[0].as_ref().unwrap()["protocolVersion"], "ggs-ext/1");
    assert_eq!(
        answers[1].as_ref().unwrap()["said"],
        json!("42:announced"),
        "the use-before-declaration sites must answer, not throw"
    );
}

#[test]
fn a_class_field_initializer_reading_a_module_const_evaluates() {
    // The kimi-code shape: a class static field's initializer references a const declared
    // at module scope. The initializer compiles as its own function, so the const crosses
    // a function border — the escape analysis must mark it ESCAPES (the bytecompiler then
    // keeps it in the environment the field function reads), or the field reads an
    // environment slot that was never written ("access of uninitialized binding"). The
    // import rides the dynamic path, which has no loader-level retry: the compile itself
    // has to come out clean.
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"acme.esm-field","version":"1.0.0","type":"module","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
const mod = await import('./auth.mjs');
export function activate() { return { tag: mod.AuthClient.tag(), name: mod.name }; }
ggs.onRequest((command) => {
	if (command === 'tag') return activate();
	return { unknown: command };
});
"#,
            ),
            (
                "auth.mjs",
                r#"
var helper_1 = { log: (name) => () => name };
export const name = 'auth';
export const AuthClient = class AuthClient extends Object {
	static tag = (0, helper_1.log)('auth');
	static DEFAULT = { resolved: async (config) => config };
	constructor(options) { super(); this.key = options?.key; }
	async getHeaders() { return { tag: AuthClient.tag() }; }
};
"#,
            ),
        ],
    )
    .join("main.js");

    let answers = serve(entry, &[initialize(), run_command("tag", json!([]))]);
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert_eq!(answers[0].as_ref().unwrap()["protocolVersion"], "ggs-ext/1");
    assert_eq!(
        answers[1].as_ref().unwrap()["tag"],
        json!("auth"),
        "the static field initializer must read the module const, not an uninitialized slot"
    );
}

#[test]
fn an_esm_dependency_with_a_use_before_its_declaration_links_all_escaping() {
    // Boa compiles a module's bytecode when the graph LINKS, not when it parses — so the
    // register-local walls (a compiler panic, a static TDZ throw baked into a site used
    // before its declaration point) are checked around `link`, for every module of the
    // graph. Here the tripping shape (vscode_shim_boa's repro: a block-scoped binding read
    // before its class declaration) sits in a statically imported dependency. Its branch
    // is dead, so both images answer alike: what the test pins is that the link-time
    // check fired and the graph reloaded all-escaping before anything evaluated — the old
    // check read the trip flag right after a parse, which never compiles, so it could
    // never fire. The graph loads through `require(esm)` inside a request, so the
    // degrade's log crosses the wire (bootstrap runs before any emitter is attached).
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"acme.esm-dep-tdz","version":"1.0.0","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
ggs.onRequest((command) => {
    if (command === 'announce') return { said: require('./entry.mjs').answered };
    return { unknown: command };
});
"#,
            ),
            (
                "entry.mjs",
                r#"
export { answered } from './dep.mjs';
"#,
            ),
            (
                "dep.mjs",
                r#"
if (false) { let probe = typeof Later; class Later {} }
function outer() {
    const value = helper();
    function helper() { return 41 + 1; }
    return value;
}
export const answered = outer() + ':' + announce();
function announce() { return 'announced'; }
"#,
            ),
        ],
    )
    .join("main.js");

    let (answers, logs) =
        serve_with_logs(entry, &[initialize(), run_command("announce", json!([]))]);
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert_eq!(
        answers[1].as_ref().unwrap()["said"],
        json!("42:announced"),
        "the dependency's use-before-declaration sites must answer, not throw"
    );
    assert!(
        logs.iter().any(|line| line.contains("entry.mjs")
            && line
                .contains("used a binding before its declaration point; recompiling all-escaping")),
        "the link-time check fired and the graph reloaded all-escaping: {logs:?}"
    );
}

#[test]
fn the_prelude_web_streams_intl_and_message_ports_behave_like_nodes() {
    // The shims kimi-code's bundle needed, held to Node's semantics:
    // - a multi-byte character split across chunks survives TextDecoderStream (a network
    //   read cuts anywhere; decoding each chunk alone turned CJK text into U+FFFD);
    // - `pipeThrough` exists — the shape every SSE client is written in;
    // - a TransformStream's async transform sees its chunks one at a time, in order;
    // - MessagePort delivers on a later turn, to addEventListener listeners too;
    // - Intl.DateTimeFormat's default year is numeric, and Collator sorts numerically.
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"acme.web-shims","version":"1.0.0","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
ggs.onRequest(async (command) => {
    if (command !== 'probe') return { unknown: command };
    const bytes = new TextEncoder().encode('前后');
    const source = new ReadableStream({
        start(controller) {
            controller.enqueue(bytes.slice(0, 2));
            controller.enqueue(bytes.slice(2, 4));
            controller.enqueue(bytes.slice(4));
            controller.close();
        }
    });
    let text = '';
    for await (const piece of source.pipeThrough(new TextDecoderStream())) text += piece;

    const seen = [];
    const pair = new TransformStream({
        async transform(chunk, controller) {
            await new Promise((resolve) => setTimeout(resolve, chunk === 1 ? 20 : 0));
            seen.push(chunk);
            controller.enqueue(chunk * 10);
        }
    });
    const writer = pair.writable.getWriter();
    writer.write(1);
    writer.write(2);
    writer.close();
    const out = [];
    for await (const value of pair.readable) out.push(value);

    const channel = new MessageChannel();
    const got = [];
    let inSenderCall = true;
    channel.port2.addEventListener('message', (event) => got.push([event.data, inSenderCall]));
    channel.port1.postMessage({ n: 1 });
    inSenderCall = false;
    await new Promise((resolve) => setTimeout(resolve, 10));

    const year = new Intl.DateTimeFormat('en-US')
        .formatToParts(new Date(2026, 9, 2))
        .find((part) => part.type === 'year').value;
    const sorted = ['a10', 'a2'].sort(new Intl.Collator(undefined, { numeric: true }).compare);
    return { text, seen, out, got, year, sorted };
});
"#,
            ),
        ],
    )
    .join("main.js");

    let answers = serve(entry, &[initialize(), run_command("probe", json!([]))]);
    let probe = answers[1].as_ref().expect("the probe answered");
    assert_eq!(probe["text"], json!("前后"), "{probe}");
    assert_eq!(probe["seen"], json!([1, 2]), "{probe}");
    assert_eq!(probe["out"], json!([10, 20]), "{probe}");
    assert_eq!(probe["got"], json!([[{ "n": 1 }, false]]), "{probe}");
    assert_eq!(probe["year"], json!("2026"), "{probe}");
    assert_eq!(probe["sorted"], json!(["a2", "a10"]), "{probe}");
}

#[test]
fn an_activation_that_never_settles_still_registers_and_serves_its_commands() {
    // kimi-code's activate() awaits a login probe that pends on the outside world. The
    // activation promise is parked, not settled inline — and what the activation already
    // registered must cross to the workbench at once (`commands.registerBatch`), and a
    // command whose handler is live must answer without waiting out the settle budget.
    // Before: the registrations stayed queued in the shim forever (the flush ran only on
    // settlement), and every command waited the full budget first.
    let shim = std::env::var("GGS_VSCODE_SHIM")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("../target/studio/vscode-shim.cjs"));
    if !shim.is_file() {
        eprintln!("skipping: no vscode-shim.cjs built");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"pending","publisher":"acme","version":"1.0.0","main":"main.js"}"#,
            ),
            (
                "main.js",
                r#"
const vscode = require('vscode');
module.exports.activate = function () {
    vscode.commands.registerCommand('pending.early', () => 'EARLY');
    return new Promise(() => {});
};
"#,
            ),
        ],
    )
    .join("main.js");

    let (requests_tx, requests_rx) = std::sync::mpsc::channel::<String>();
    let (output_tx, output_rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        ggs_node::serve_on(
            entry,
            ChannelReader::from(requests_rx),
            ChannelWriter(output_tx),
        );
    });

    let registered = Arc::new(Mutex::new(Vec::<String>::new()));
    // Answer host asks (recording the registration batches) until response `id` crosses.
    let wait_for = |id: u64| -> Value {
        loop {
            let line = output_rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("the backend fell silent");
            let Ok(wire) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
                let host_id = wire["id"].as_u64().unwrap_or_default();
                let inner = wire["params"]["method"].as_str().unwrap_or_default();
                if inner == "commands.registerBatch" {
                    let batch = &wire["params"]["args"][0];
                    for id in batch.as_array().into_iter().flatten() {
                        registered
                            .lock()
                            .unwrap()
                            .push(id.as_str().unwrap_or_default().to_owned());
                    }
                }
                let answer = if inner == "host.env" {
                    json!({ "settings": {}, "language": "en", "state": { "global": {}, "workspace": {} } })
                } else {
                    Value::Null
                };
                requests_tx
                    .send(ggs_proto::response(host_id, Ok(answer)))
                    .unwrap();
                continue;
            }
            if wire["id"].as_u64() == Some(id) {
                return wire;
            }
        }
    };

    requests_tx
        .send(ggs_proto::request(
            1,
            "initialize",
            json!({
                "protocolVersion": "ggs-ext/1",
                "extensionId": "acme.pending",
                "extensionPath": tmp.path().join("pkg").display().to_string(),
                "workspaceFolders": [],
            }),
        ))
        .unwrap();
    assert_eq!(wait_for(1)["result"]["protocolVersion"], "ggs-ext/1");

    let asked = std::time::Instant::now();
    requests_tx
        .send(ggs_proto::request(
            2,
            "runCommand",
            json!({ "command": "pending.early", "args": [] }),
        ))
        .unwrap();
    let answer = wait_for(2);
    assert_eq!(answer["result"], "EARLY", "{answer:?}");
    assert!(
        asked.elapsed() < std::time::Duration::from_secs(10),
        "a live handler answered without waiting out the pending activation ({:?})",
        asked.elapsed()
    );
    assert!(
        registered
            .lock()
            .unwrap()
            .iter()
            .any(|id| id == "pending.early"),
        "the pending activation's registration crossed to the workbench: {:?}",
        registered.lock().unwrap()
    );
}

/// Deep nesting fails as an ordinary error, never a stack overflow. Boa's parser, its
/// `JSON.stringify`, `Array.prototype.join` and `flat` recurse natively once per level;
/// on the old 2 MiB JS thread a hundred nested closures, two hundred nested parentheses
/// or a 700-deep array handed to `String()` overflowed the stack — 0xC00000FD, the whole
/// backend dead. Now the JS thread has room for real code, and what is deeper still is a
/// catchable `RangeError` / `SyntaxError` with the runtime serving on.
#[test]
fn deep_nesting_fails_as_an_error_never_a_stack_overflow() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
const N = 200000;
function nestedObject(n) { let o = {}; for (let i = 0; i < n; i++) o = { a: o }; return o; }
function nestedArray(n) { let o = []; for (let i = 0; i < n; i++) o = [o]; return o; }
function attempt(work) {
    try { return { ok: work() }; } catch (error) { return { error: String(error) }; }
}
ggs.onRequest((command) => {
    switch (command) {
        case 'stringify': return attempt(() => JSON.stringify(nestedObject(N)).length);
        case 'join': return attempt(() => String(nestedArray(N)).length);
        case 'flat': return attempt(() => nestedArray(N).flat(Infinity).length);
        case 'parens': return attempt(() => typeof new Function('return ' + '('.repeat(N) + '1' + ')'.repeat(N)));
        // What real bundles nest: well inside the room the JS thread now has.
        case 'closures': return attempt(() => {
            const source = '(function(){return '.repeat(300) + '7' + '})()'.repeat(300);
            return new Function('return ' + source)();
        });
        case 'ping': return 'pong';
    }
});
"#,
        )],
    )
    .join("main.js");
    let answers = serve(
        entry,
        &[
            initialize(),
            run_command("stringify", json!([])),
            run_command("join", json!([])),
            run_command("flat", json!([])),
            run_command("parens", json!([])),
            run_command("closures", json!([])),
            run_command("ping", json!([])),
        ],
    );
    assert_eq!(answers.len(), 7, "{answers:?}");
    for (at, name) in [(1, "stringify"), (2, "join"), (3, "flat"), (4, "parens")] {
        let answer = answers[at].as_ref().expect("answered, not dropped");
        let error = answer["error"].as_str().unwrap_or_default();
        assert!(
            answer.get("ok").is_some() || error.contains("Maximum call stack size exceeded"),
            "{name} answered or failed as a stack error: {answer}"
        );
    }
    assert_eq!(
        answers[5].as_ref().unwrap()["ok"],
        json!(7),
        "three hundred nested closures compile and run: {answers:?}"
    );
    assert_eq!(
        answers[6].as_ref().unwrap(),
        &json!("pong"),
        "the runtime serves on"
    );
}

/// A child's exit is reported even while a grandchild still holds the child's stdout —
/// the exit watcher used to join the pipe readers without bound, so a CLI that left a
/// background process behind (an MCP server, git's credential helper) never reported
/// `exit` and the awaiting extension hung. The grandchild here lives ~6 s; the exit must
/// cross well before it is gone.
#[test]
fn a_childs_exit_is_reported_while_a_grandchild_holds_its_pipes() {
    let (file, args) = if cfg!(windows) {
        (
            "cmd",
            r#"["/c", "start /b ping -n 7 127.0.0.1 & echo child-done"]"#,
        )
    } else {
        ("sh", r#"["-c", "sleep 6 & echo child-done"]"#)
    };
    let tmp = tempfile::tempdir().unwrap();
    let main = format!(
        r#"
const {{ spawn }} = require('child_process');
ggs.onRequest(() => new Promise((resolve) => {{
    const started = Date.now();
    let out = '';
    const child = spawn({file:?}, {args});
    child.stdout.on('data', (chunk) => {{ out += String(chunk); }});
    child.on('exit', (code) => resolve({{ code, ms: Date.now() - started, sawOutput: out.includes('child-done') }}));
}}));
"#
    );
    let entry = make_package(tmp.path(), &[("main.js", &main)]).join("main.js");
    let answers = serve(entry, &[initialize(), run_command("go", json!([]))]);
    let answer = answers[1].as_ref().expect("the exit was reported");
    assert_eq!(
        answer["sawOutput"],
        json!(true),
        "the child's own output arrived first: {answer}"
    );
    let ms = answer["ms"].as_f64().unwrap_or(f64::MAX);
    assert!(
        ms < 5000.0,
        "the exit crossed before the grandchild ended: {answer}"
    );
}

/// The live check's 11/13 run (2026-10-04): a process-hosted extension's `configChanged`
/// push crossed to the ggs-node shim's `handleHostEvent` (Rust-side tracing proved the
/// delivery), yet the extension's `onDidChangeConfiguration` listener never woke and its
/// logger stayed off — while the same shim code passes the jsdom suite. This repro runs
/// the full-fidelity environment (the real prelude, builtins and shim, driven the way
/// `ext_process_push_event` drives it) and splits the two halves so the broken one names
/// itself: does the pushed setting read back through `getConfiguration`, and does the
/// listener fire.
#[test]
fn a_config_changed_push_updates_the_settings_and_fires_the_listener_in_boa() {
    // The shim file the frame program evaluates (the dev layout prepare writes); a
    // checkout without a built shim skips this suite.
    let shim = std::env::var("GGS_VSCODE_SHIM")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("../target/studio/vscode-shim.cjs"));
    if !shim.is_file() {
        eprintln!("skipping: no vscode-shim.cjs built");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[
            (
                "package.json",
                r#"{"name":"cfg","publisher":"acme","version":"1.0.0","main":"./out/extension"}"#,
            ),
            (
                "out/extension.js",
                r#"
const vscode = require('vscode');
module.exports.activate = function () {
    globalThis.__ggsProbe = { fired: [] };
    globalThis.__ggsProbe.before = vscode.workspace.getConfiguration('git-graph-rs').get('enableLog', false);
    vscode.workspace.onDidChangeConfiguration((event) => {
        globalThis.__ggsProbe.fired.push(event.affectsConfiguration('git-graph-rs'));
        globalThis.__ggsProbe.after = vscode.workspace.getConfiguration('git-graph-rs').get('enableLog');
    });
    vscode.commands.registerCommand('cfg.probe', () => JSON.stringify(globalThis.__ggsProbe));
};
"#,
            ),
        ],
    )
    .join("out/extension");

    let (requests_tx, requests_rx) = std::sync::mpsc::channel::<String>();
    let (output_tx, output_rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        ggs_node::serve_on(
            entry,
            ChannelReader::from(requests_rx),
            ChannelWriter(output_tx),
        );
    });
    let read_line = || -> String {
        match output_rx.recv_timeout(std::time::Duration::from_secs(60)) {
            Ok(line) => line,
            Err(_) => panic!("the backend fell silent"),
        }
    };

    let mut next_id = 1u64;
    requests_tx
        .send(ggs_proto::request(
            next_id,
            "initialize",
            json!({
                "protocolVersion": "ggs-ext/1",
                "extensionId": "acme.cfg",
                "extensionPath": tmp.path().join("pkg").display().to_string(),
                "workspaceFolders": [],
            }),
        ))
        .unwrap();
    let handshake;
    loop {
        let line = read_line();
        let Ok(wire) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
            let id = wire["id"].as_u64().unwrap_or_default();
            let inner = wire["params"]["method"].as_str().unwrap_or_default();
            let answer = if inner == "host.env" {
                // The activation-time snapshot: the setting was written after the backend
                // started, the live shape.
                json!({ "settings": {}, "defaults": {}, "language": "en", "state": { "global": {}, "workspace": {} } })
            } else {
                Value::Null
            };
            requests_tx
                .send(ggs_proto::response(id, Ok(answer)))
                .unwrap();
            continue;
        }
        if wire["id"].as_u64() == Some(next_id) {
            handshake = wire;
            break;
        }
    }
    assert_eq!(handshake["result"]["protocolVersion"], "ggs-ext/1");

    // The probe command orders behind the queued activation; its answer is the
    // activation-time read.
    let run_probe = |requests_tx: &std::sync::mpsc::Sender<String>, next_id: u64| -> String {
        requests_tx
            .send(ggs_proto::request(
                next_id,
                "runCommand",
                json!({ "command": "cfg.probe", "args": [] }),
            ))
            .unwrap();
        loop {
            let line = read_line();
            let Ok(wire) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if wire.get("method").and_then(Value::as_str) == Some("ggs.hostRequest") {
                let id = wire["id"].as_u64().unwrap_or_default();
                requests_tx
                    .send(ggs_proto::response(id, Ok(Value::Null)))
                    .unwrap();
                continue;
            }
            if wire["id"].as_u64() == Some(next_id) {
                return wire["result"].as_str().unwrap_or_default().to_owned();
            }
        }
    };

    next_id += 1;
    let before = run_probe(&requests_tx, next_id);
    assert_eq!(
        before, r#"{"fired":[],"before":false}"#,
        "the activation-time read starts false: {before}"
    );

    // The push, written exactly as `ext_process_push_event` writes it: a `ggs.hostEvent`
    // notification with the frame's event object.
    next_id += 1;
    let _ = next_id;
    requests_tx
        .send(
            serde_json::json!({
                "jsonrpc": "2.0",
                "method": "ggs.hostEvent",
                "params": {
                    "type": "__studioExtEvent",
                    "event": "configChanged",
                    "settings": { "git-graph-rs.enableLog": true }
                }
            })
            .to_string(),
        )
        .unwrap();

    // The post-push read: the setting answers true and the listener fired with a
    // section-matching event. The wire does not ORDER a notification against a request
    // that follows it — `serve_plugin_on_with_responses` runs notifications on their own
    // thread and every request on a fresh one, so this probe can overtake the still-queued
    // push (first seen on a loaded Linux CI runner, 2026-10-13). Read until the push
    // lands, bounded: each probe answers the frame's whole accumulated state.
    let expected = r#"{"fired":[true],"before":false,"after":true}"#;
    let mut after = String::new();
    for _ in 0..100 {
        next_id += 1;
        after = run_probe(&requests_tx, next_id);
        if after == expected {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(
        after, expected,
        "the push must update the settings and fire the listener: {after}"
    );
}

#[test]
fn hmac_and_hkdf_answer_nodes_vectors() {
    // RFC 4231 test case 1 (HMAC-SHA256) and RFC 5869 test case 1 (HKDF-SHA256): the
    // same vectors Node's crypto answers, over the pretend runtime's prelude surfaces
    // (Claude Remote's pairing proofs and frame-key derivation ride them).
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "index.js",
            r#"
const crypto = require('crypto');
const key = Buffer.alloc(20, 0x0b);
const mac = crypto.createHmac('sha256', key).update('Hi There').digest('hex');
const multi = crypto.createHmac('sha256', 'k').update('a').update('b').digest('hex');
const ikm = Buffer.alloc(22, 0x0b);
const salt = Buffer.from([0,1,2,3,4,5,6,7,8,9,10,11,12]);
const info = Buffer.from([0xf0,0xf1,0xf2,0xf3,0xf4,0xf5,0xf6,0xf7,0xf8,0xf9]);
const okm = Buffer.from(crypto.hkdfSync('sha256', ikm, salt, info, 42)).toString('hex');
const stringInputs = crypto.createHmac('sha256', Buffer.from('key')).update(Buffer.from('data')).digest('base64');
let threw = '';
try { crypto.createHmac('md5', 'k'); } catch (e) { threw = String(e.message); }
module.exports.dispatch = (cmd) => ({ mac, multi, okm, stringInputs, threw });
"#,
        )],
    );
    let answers = serve(entry, &[initialize(), run_command("x", json!(null))]);
    let result = answers[1]
        .as_ref()
        .expect("the command ran")
        .as_object()
        .unwrap();
    assert_eq!(
        result["mac"].as_str().unwrap(),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    // update chains hash the concatenation: HMAC(k, "ab") — the RFC 4231 shape over
    // other bytes, checked against the same derivation Node answers.
    assert_eq!(
        result["multi"].as_str().unwrap(),
        // HMAC-SHA256("k", "ab")
        "7475bb119fe9b74cc0af5014a49d80ab23bd1ac82987e7696cdc242288654436"
    );
    assert_eq!(
        result["okm"].as_str().unwrap(),
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
    );
    // The base64 rendering of HMAC-SHA256("key", "data"), Node's own encoding path.
    assert_eq!(
        result["stringInputs"].as_str().unwrap(),
        "UDH+PZicbRU3oBP6bnOdojRj/a7DtwE32Cjjas4iG9A="
    );
    assert!(
        result["threw"]
            .as_str()
            .unwrap()
            .contains("Unknown HMAC digest"),
        "{result:?}"
    );
}

#[test]
fn runtime_identity_matches_vscode_and_node_22() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
const Module = require('module');
ggs.onRequest(() => ({
    version: process.version,
    nghttp2: process.versions.nghttp2,
    electron: process.versions.electron,
    chrome: process.versions.chrome,
    openssl: process.versions.openssl,
    title: process.title,
    tls: process.features.tls,
    builtinBare: Module.isBuiltin('http2'),
    builtinNode: Module.isBuiltin('node:http2'),
    builtinList: Module.builtinModules.includes('http2'),
}));
"#,
        )],
    )
    .join("main.js");
    let answers = serve(entry, &[initialize(), run_command("probe", json!([]))]);
    let res = answers[1].as_ref().expect("identity probe answered");
    assert_eq!(res["version"], json!("v22.0.0"));
    assert_eq!(res["nghttp2"], json!("1.63.0"));
    assert_eq!(res["electron"], json!("34.3.2"));
    assert_eq!(res["chrome"], json!("132.0.6834.210"));
    assert_eq!(res["openssl"], json!("3.0.15"));
    assert_eq!(res["title"], json!("node"));
    assert_eq!(res["tls"], json!(true));
    assert_eq!(res["builtinBare"], json!(true));
    assert_eq!(res["builtinNode"], json!(true));
    assert_eq!(res["builtinList"], json!(true));
}

#[test]
fn cookie_jar_persists_across_redirects_and_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
const http = require('http');
ggs.onRequest(async () => {
    const server = http.createServer((req, res) => {
        if (req.url === '/login') {
            res.writeHead(302, {
                Location: '/profile',
                'Set-Cookie': ['sid=s123; Path=/; HttpOnly', 'theme=dark; Path=/'],
            });
            res.end();
            return;
        }
        if (req.url === '/manual') {
            res.writeHead(302, {
                Location: '/profile',
                'Set-Cookie': 'm=1; Path=/',
            });
            res.end();
            return;
        }
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ url: req.url, cookie: req.headers.cookie || '' }));
    });
    await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
    const base = `http://127.0.0.1:${server.address().port}`;

    const loginRes = await fetch(`${base}/login`);
    const loginBody = await loginRes.json();

    const profileRes = await fetch(`${base}/profile`);
    const profileBody = await profileRes.json();

    const manualRes = await fetch(`${base}/manual`, { redirect: 'manual' });
    const setCookies = manualRes.headers.getSetCookie();

    await new Promise((resolve) => server.close(resolve));
    return {
        redirected: loginRes.redirected,
        loginBody,
        profileBody,
        manualStatus: manualRes.status,
        manualRedirected: manualRes.redirected,
        setCookies,
    };
});
"#,
        )],
    )
    .join("main.js");
    let answers = serve(entry, &[initialize(), run_command("cookies", json!([]))]);
    let res = answers[1].as_ref().expect("cookie probe answered");
    assert_eq!(res["redirected"], json!(true), "{res}");
    assert_eq!(res["loginBody"]["url"], json!("/profile"), "{res}");
    let login_cookie = res["loginBody"]["cookie"].as_str().unwrap_or("");
    assert!(login_cookie.contains("sid=s123"), "{res}");
    assert!(login_cookie.contains("theme=dark"), "{res}");
    let profile_cookie = res["profileBody"]["cookie"].as_str().unwrap_or("");
    assert!(profile_cookie.contains("sid=s123"), "{res}");
    assert!(profile_cookie.contains("theme=dark"), "{res}");
    assert_eq!(res["manualStatus"], json!(302), "{res}");
    assert_eq!(res["manualRedirected"], json!(false), "{res}");
    assert_eq!(res["setCookies"], json!(["m=1; Path=/"]), "{res}");
}

#[test]
fn http2_server_and_client_multiplex_streams_and_ping() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
const http2 = require('node:http2');
ggs.onRequest(async () => {
    const server = http2.createServer();
    server.on('stream', (stream, headers) => {
        const path = headers[':path'];
        if (path === '/hello') {
            stream.respond({ ':status': 200, 'x-server': 'h2' });
            stream.end('hello-h2');
            return;
        }
        if (path === '/echo') {
            const chunks = [];
            stream.on('data', (chunk) => chunks.push(Buffer.from(chunk)));
            stream.on('end', () => {
                const body = Buffer.concat(chunks).toString('utf8');
                stream.respond({ ':status': 200, 'content-type': 'text/plain' }, { waitForTrailers: true });
                stream.on('wantTrailers', () => {
                    stream.sendTrailers({ 'x-trailer': 'done' });
                });
                stream.end('echo:' + body);
            });
        }
    });
    await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
    const port = server.address().port;
    const client = http2.connect(`http://127.0.0.1:${port}`);

    const helloPromise = new Promise((resolve, reject) => {
        const req = client.request({ ':path': '/hello', ':method': 'GET' });
        let status = 0;
        let xServer = '';
        let body = '';
        req.on('response', (h) => {
            status = h[':status'];
            xServer = h['x-server'];
        });
        req.on('data', (c) => { body += c.toString(); });
        req.on('end', () => resolve({ status, xServer, body }));
        req.on('error', reject);
        req.end();
    });

    const echoPromise = new Promise((resolve, reject) => {
        const req = client.request({ ':path': '/echo', ':method': 'POST' });
        let status = 0;
        let body = '';
        let trailer = '';
        req.on('response', (h) => { status = h[':status']; });
        req.on('data', (c) => { body += c.toString(); });
        req.on('trailers', (t) => { trailer = t['x-trailer'] || ''; });
        req.on('end', () => resolve({ status, body, trailer }));
        req.on('error', reject);
        req.write('abc');
        req.end('def');
    });

    const pingPromise = new Promise((resolve, reject) => {
        client.ping(Buffer.from('12345678'), (err, duration, payload) => {
            if (err) reject(err);
            else resolve({ ok: true, duration: typeof duration === 'number', payload: payload.toString('utf8') });
        });
    });

    const [hello, echo, ping] = await Promise.all([helloPromise, echoPromise, pingPromise]);
    await new Promise((resolve) => client.close(resolve));
    await new Promise((resolve) => server.close(resolve));
    return { hello, echo, ping };
});
"#,
        )],
    )
    .join("main.js");
    let answers = serve(entry, &[initialize(), run_command("h2", json!([]))]);
    let res = answers[1].as_ref().expect("http2 probe answered");
    assert_eq!(res["hello"]["status"], json!(200), "{res}");
    assert_eq!(res["hello"]["xServer"], json!("h2"), "{res}");
    assert_eq!(res["hello"]["body"], json!("hello-h2"), "{res}");
    assert_eq!(res["echo"]["status"], json!(200), "{res}");
    assert_eq!(res["echo"]["body"], json!("echo:abcdef"), "{res}");
    assert_eq!(res["echo"]["trailer"], json!("done"), "{res}");
    assert_eq!(res["ping"]["ok"], json!(true), "{res}");
    assert_eq!(res["ping"]["duration"], json!(true), "{res}");
    assert_eq!(res["ping"]["payload"], json!("12345678"), "{res}");
}

#[test]
fn zlib_gzip_deflate_brotli_streams_and_crc32_work_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
const zlib = require('node:zlib');
const { Readable, PassThrough, pipeline } = require('node:stream');
ggs.onRequest(async () => {
    const sample = 'hello vscode compatibility '.repeat(20);
    const gz = zlib.gzipSync(sample);
    const ungz = zlib.gunzipSync(gz).toString('utf8');
    const def = zlib.deflateSync(sample);
    const inf = zlib.inflateSync(def).toString('utf8');
    const raw = zlib.deflateRawSync(sample);
    const unraw = zlib.inflateRawSync(raw).toString('utf8');
    const br = zlib.brotliCompressSync(sample);
    const unbr = zlib.brotliDecompressSync(br).toString('utf8');
    const unzipGz = zlib.unzipSync(gz).toString('utf8');
    const unzipDef = zlib.unzipSync(def).toString('utf8');

    const asyncGz = await new Promise((resolve, reject) => {
        zlib.gzip(sample, (err, buf) => (err ? reject(err) : resolve(buf)));
    });
    const asyncUngz = await new Promise((resolve, reject) => {
        zlib.gunzip(asyncGz, (err, buf) => (err ? reject(err) : resolve(buf.toString('utf8'))));
    });

    const chunks = [];
    const sink = new PassThrough();
    sink.on('data', (c) => chunks.push(Buffer.from(c)));
    await new Promise((resolve, reject) => {
        pipeline(Readable.from([sample.slice(0, 100), sample.slice(100)]), zlib.createGzip(), zlib.createGunzip(), sink, (err) => (err ? reject(err) : resolve()));
    });
    const streamed = Buffer.concat(chunks).toString('utf8');
    const crc = zlib.crc32('hello');
    return {
        gzOk: ungz === sample && gz.length < sample.length,
        defOk: inf === sample,
        rawOk: unraw === sample,
        brOk: unbr === sample && br.length < sample.length,
        unzipOk: unzipGz === sample && unzipDef === sample,
        asyncOk: asyncUngz === sample,
        streamOk: streamed === sample,
        crc,
    };
});
"#,
        )],
    )
    .join("main.js");
    let answers = serve(entry, &[initialize(), run_command("zlib", json!([]))]);
    let res = answers[1].as_ref().expect("zlib probe answered");
    assert_eq!(res["gzOk"], json!(true), "{res}");
    assert_eq!(res["defOk"], json!(true), "{res}");
    assert_eq!(res["rawOk"], json!(true), "{res}");
    assert_eq!(res["brOk"], json!(true), "{res}");
    assert_eq!(res["unzipOk"], json!(true), "{res}");
    assert_eq!(res["asyncOk"], json!(true), "{res}");
    assert_eq!(res["streamOk"], json!(true), "{res}");
    assert_eq!(res["crc"], json!(0x3610a686u32), "{res}");
}

#[test]
fn tls_sockets_and_https_server_work_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let cert = "-----BEGIN CERTIFICATE-----\n\
MIICyzCCAbOgAwIBAgIJAII7s9qQL7prMA0GCSqGSIb3DQEBCwUAMBQxEjAQBgNV\n\
BAMMCWxvY2FsaG9zdDAgFw0yNjExMjgwMDMxMDNaGA8yMTI2MTEwNDAwMzEwM1ow\n\
FDESMBAGA1UEAwwJbG9jYWxob3N0MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIB\n\
CgKCAQEA822TE8P+ajT5nv2OMceaUpkD7O8yGjH3ePaUF7kvth2GHYXmp6uM3lzy\n\
vykhAeww3Q8Lk6cVtWEanOJ11eYaPUGXjF5skZ9uInRLhvMMUcur0+p5zOKxUps4\n\
MUrGCpP2nM2Gxz1xa60D3LmF449DZifTWlPg42jrdhanviYROxjeod63LW8D/m+R\n\
PclqEgYH/4PGaEX7QMFk28vrugCmVytmsmrvBYHQ7Xa6kY3cjKxtUVmGrM6xUZqJ\n\
MdYksqURC1uXWxPbFS6IWiDKhD0IJ2ZzYhKXXV/qpAqc7EOWrBZRUoae59h8di1Q\n\
tUMqZCoc6OQP3lt++bgkwWxb0U+9TQIDAQABox4wHDAaBgNVHREEEzARgglsb2Nh\n\
bGhvc3SHBH8AAAEwDQYJKoZIhvcNAQELBQADggEBALFA9xDBJKIudg1gf/YsDbSL\n\
+r6+62rqg8bjwBMZNzQ5pg34D2mT3e/Evm56gaGbPSVyA+qyHCWC9z4AMfgpbMew\n\
dFlc8uMmUBlIyoL53E9zDgu5njBexkmKDmWlO9VKeBCIAIBTkzRjpdNRJr1ZQ++a\n\
e1JGXe2a+OB266sCCgTylLZa+VIS/LhIfKtv67Q2GVAz68/PnBQXYoafUA83PnTK\n\
jA85OJgeJ1xbyhtpt9m/NKre6Q8bIaNr4sXNjCxAf7x4875wwVQ2Xf3zwzKtmBgN\n\
WGc+AVPOIo06CX8xTIbl8k8H7eVWtPu4kmCZoV9FKKknrURVW5YK9swIUI6g3qE=\n\
-----END CERTIFICATE-----\n";
    let key = "-----BEGIN PRIVATE KEY-----\n\
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQDzbZMTw/5qNPme\n\
/Y4xx5pSmQPs7zIaMfd49pQXuS+2HYYdheanq4zeXPK/KSEB7DDdDwuTpxW1YRqc\n\
4nXV5ho9QZeMXmyRn24idEuG8wxRy6vT6nnM4rFSmzgxSsYKk/aczYbHPXFrrQPc\n\
uYXjj0NmJ9NaU+DjaOt2Fqe+JhE7GN6h3rctbwP+b5E9yWoSBgf/g8ZoRftAwWTb\n\
y+u6AKZXK2ayau8FgdDtdrqRjdyMrG1RWYaszrFRmokx1iSypRELW5dbE9sVLoha\n\
IMqEPQgnZnNiEpddX+qkCpzsQ5asFlFShp7n2Hx2LVC1QypkKhzo5A/eW375uCTB\n\
bFvRT71NAgMBAAECggEALagrodVs7napKwzbkrKhW0Sf29yxRQCCLgnxlNGDBWFc\n\
OkVXEbO3ZC2Cyh/otPeb4ppjzXnVNIPV/f7rowbZfQvEZOuA6X9BpOyzDcigUuck\n\
f0bHOYp7P8clLvmbU3iVFKvnz47SqyN0Sf3yAtBoD80AczywPXb8UtXE+IEjUjXm\n\
RjsNOMEfF8c78GVvju3GlIA8OXMmRYHLplO9Vm2nykXqO4xcFuNQ8CnMfBxQQKes\n\
S85GGLvZivyFputeqBbDuQ+UvQw25K2bM6KO/AaZMES/BK0qtrrRFxxMCxJx2Vnu\n\
26+0mbzQD7MMY0lXkmmHKdbqNQHRq5QmYeweTaHyAQKBgQD73cht3uwa/tTUklxR\n\
comBZCN5dNgTK5ACthakpckDdco2n6Q53h0mjrxIEqpssy1Je10/lv+JSVsPjeKL\n\
Y538oJEBD4G2yRaKga2oN9zL0j9kgioWAtJ8FeJ3PjRn/OrLyrJ0UNRA4byqC5gu\n\
OxLcJhioJgzwxsjaRG1hMvIJbQKBgQD3bFaG37+kwH5AjRL1tcji3OEpAsVM8/PL\n\
xusZtxoZgoqp63wn9yvass+CngdAQva/dnaIFa9z3XgG2ymMaFK5yJvQmLFMrqJy\n\
8rzjg9MsRzM8VIh3RpxDnMoyBbqbfIY82pTuVFeVtN1dI1eeh4mEKzeedCltrjCl\n\
P7a/b0r3YQKBgQDI99WGvbp9a9rc5xAcuRy5DvMzZaVH3pmhYDO/Gr3DMgiw/z7m\n\
IbH24yufAq3T4ECBgpsMM2sg21R6m8cpW8pjGqe5RetFszx2NjUfpbtbMx78DtSQ\n\
DZ5v/nJenVbppqifBdTQ9PH392c389pxARfya79+5CWtNaBscO8qAKGaHQKBgFAJ\n\
a7QVjRjua+jVudxiAanhabSqgMhz4dl5b3PSF09JOzHcSz1iZ31Henj2RcIz5z3o\n\
RE+hNDB24+zT2Izi8l/G1SCVREVZ+JLWkuPGMPmRzrElZz+uR75XadDkqYjCr2ng\n\
C21NO0fiSflnBWDy1zk6AbPwP7aLMpFCGwuyJL4BAoGBAO1TvV2utgTEO+3M2N/s\n\
fK5gkAa2hZqgX5oqkkFtD0WGPlLjSccah2XK4+VVm2/vqP6kAQIeTWF96tDXJV0i\n\
LrK6tI+QT63pKfvzFNn9qXGmvcLUWCk0chS8OcxAgF8zMoKi49EKUA8W2O5aPMfM\n\
M33CXiN2NARbwXuuHk82YHtt\n\
-----END PRIVATE KEY-----\n";
    let main = format!(
        r#"
const tls = require('node:tls');
const https = require('node:https');
const CERT = {cert};
const KEY = {key};
ggs.onRequest(async () => {{
    // 1. Raw TLS echo server + client with ALPN negotiation.
    const tlsServer = tls.createServer({{ cert: CERT, key: KEY, ALPNProtocols: ['echo/1'] }}, (socket) => {{
        socket.on('data', (chunk) => socket.end('tls-echo:' + chunk.toString('utf8')));
    }});
    await new Promise((resolve, reject) => {{ tlsServer.once('error', reject); tlsServer.listen(0, '127.0.0.1', resolve); }});
    const tlsPort = tlsServer.address().port;
    const tlsRes = await new Promise((resolve, reject) => {{
        const sock = tls.connect({{ host: '127.0.0.1', port: tlsPort, servername: 'localhost', rejectUnauthorized: false, ALPNProtocols: ['echo/1'] }});
        let text = '';
        sock.on('error', reject);
        sock.on('secureConnect', () => sock.write('ping'));
        sock.on('data', (c) => {{ text += c.toString('utf8'); }});
        sock.on('end', () => resolve({{ text, alpn: sock.alpnProtocol, encrypted: sock.encrypted }}));
    }});
    await new Promise((resolve) => tlsServer.close(resolve));

    // 2. https.createServer over TLS serving an HTTP/1.1 response.
    const httpsServer = https.createServer({{ cert: CERT, key: KEY }}, (req, res) => {{
        res.writeHead(200, {{ 'content-type': 'text/plain' }});
        res.end('https-ok:' + req.url);
    }});
    await new Promise((resolve, reject) => {{ httpsServer.once('error', reject); httpsServer.listen(0, '127.0.0.1', resolve); }});
    const httpsPort = httpsServer.address().port;
    const httpsRes = await new Promise((resolve, reject) => {{
        const sock = tls.connect({{ host: '127.0.0.1', port: httpsPort, servername: 'localhost', rejectUnauthorized: false }});
        let raw = '';
        sock.on('error', reject);
        sock.on('secureConnect', () => sock.write('GET /check HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n'));
        sock.on('data', (c) => {{ raw += c.toString('utf8'); }});
        sock.on('end', () => resolve(raw));
    }});
    await new Promise((resolve) => httpsServer.close(resolve));
    return {{ tlsRes, httpsOk: httpsRes.includes('200 OK') && httpsRes.includes('https-ok:/check') }};
}});
"#,
        cert = serde_json::to_string(cert).unwrap(),
        key = serde_json::to_string(key).unwrap(),
    );
    let entry = make_package(tmp.path(), &[("main.js", &main)]).join("main.js");
    let answers = serve(entry, &[initialize(), run_command("tls", json!([]))]);
    let res = answers[1].as_ref().expect("tls probe answered");
    assert_eq!(res["tlsRes"]["text"], json!("tls-echo:ping"), "{res}");
    assert_eq!(res["tlsRes"]["alpn"], json!("echo/1"), "{res}");
    assert_eq!(res["tlsRes"]["encrypted"], json!(true), "{res}");
    assert_eq!(res["httpsOk"], json!(true), "{res}");
}

#[test]
fn diagnostics_channel_and_worker_threads_message_channel_work() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
const dc = require('node:diagnostics_channel');
const wt = require('node:worker_threads');
ggs.onRequest(async () => {
    const events = [];
    const ch = dc.channel('ggs:test');
    const handler = (msg, name) => events.push({ msg, name });
    ch.subscribe(handler);
    const hasBefore = dc.hasSubscribers('ggs:test');
    ch.publish({ ok: 1 });
    ch.unsubscribe(handler);
    const hasAfter = dc.hasSubscribers('ggs:test');
    ch.publish({ ok: 2 });

    const traced = [];
    const tc = dc.tracingChannel('ggs:op');
    tc.subscribe({ start: (c) => traced.push('s:' + c.k), end: (c) => traced.push('e:' + c.result) });
    const traceResult = tc.traceSync((x) => x * 2, { k: 'a' }, null, 21);

    const mc = new wt.MessageChannel();
    const got = await new Promise((resolve) => {
        mc.port2.onmessage = (e) => resolve(e.data);
        mc.port1.postMessage({ ping: 'wt' });
    });
    return { events, hasBefore, hasAfter, traced, traceResult, got };
});
"#,
        )],
    )
    .join("main.js");
    let answers = serve(entry, &[initialize(), run_command("dc", json!([]))]);
    let res = answers[1].as_ref().expect("dc probe answered");
    assert_eq!(res["hasBefore"], json!(true), "{res}");
    assert_eq!(res["hasAfter"], json!(false), "{res}");
    assert_eq!(
        res["events"],
        json!([{ "msg": { "ok": 1 }, "name": "ggs:test" }]),
        "{res}"
    );
    assert_eq!(res["traced"], json!(["s:a", "e:42"]), "{res}");
    assert_eq!(res["traceResult"], json!(42), "{res}");
    assert_eq!(res["got"], json!({ "ping": "wt" }), "{res}");
}

#[test]
fn worker_threads_worker_runs_isolated_thread_with_parent_port_and_worker_data() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
const { Worker, isMainThread } = require('node:worker_threads');
ggs.onRequest(async () => {
    const worker = new Worker(
        `
        const { parentPort, workerData, isMainThread, threadId } = require('node:worker_threads');
        parentPort.on('message', (msg) => {
            parentPort.postMessage({
                echo: msg.value * workerData.factor,
                isMainThread,
                threadId
            });
            parentPort.close();
        });
        `,
        { eval: true, workerData: { factor: 3 } }
    );
    const messages = [];
    let online = false;
    worker.on('online', () => { online = true; });
    worker.on('message', (m) => messages.push(m));
    const exitCode = await new Promise((resolve, reject) => {
        worker.on('error', reject);
        worker.on('exit', resolve);
        worker.postMessage({ value: 14 });
    });
    return {
        parentIsMain: isMainThread,
        workerThreadId: worker.threadId,
        online,
        messages,
        exitCode,
    };
});
"#,
        )],
    )
    .join("main.js");
    let answers = serve(entry, &[initialize(), run_command("worker", json!([]))]);
    let res = answers[1].as_ref().expect("worker probe answered");
    assert_eq!(res["parentIsMain"], json!(true), "{res}");
    assert_eq!(res["online"], json!(true), "{res}");
    assert_eq!(res["exitCode"], json!(0), "{res}");
    assert_eq!(res["messages"][0]["echo"], json!(42), "{res}");
    assert_eq!(res["messages"][0]["isMainThread"], json!(false), "{res}");
    assert_eq!(
        res["messages"][0]["threadId"], res["workerThreadId"],
        "{res}"
    );
}

#[test]
fn global_websocket_client_speaks_rfc6455_over_ws() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
const http = require('node:http');
const crypto = require('node:crypto');
const WS_GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11';
function makeServerFrame(opcode, payload) {
    const buf = Buffer.from(payload);
    const head = Buffer.from([0x80 | opcode, buf.length]);
    return Buffer.concat([head, buf]);
}
ggs.onRequest(async () => {
    const server = http.createServer();
    server.on('upgrade', (req, socket) => {
        const key = req.headers['sec-websocket-key'];
        const accept = crypto.createHash('sha1').update(key + WS_GUID).digest('base64');
        socket.write(
            'HTTP/1.1 101 Switching Protocols\r\n' +
            'Upgrade: websocket\r\n' +
            'Connection: Upgrade\r\n' +
            `Sec-WebSocket-Accept: ${accept}\r\n\r\n`
        );
        socket.on('data', (chunk) => {
            const b0 = chunk[0];
            const opcode = b0 & 0x0f;
            const len = chunk[1] & 0x7f;
            const mask = chunk.subarray(2, 6);
            const payload = Buffer.alloc(len);
            for (let i = 0; i < len; i++) payload[i] = chunk[6 + i] ^ mask[i & 3];
            if (opcode === 1) {
                socket.write(makeServerFrame(1, 'ws-echo:' + payload.toString('utf8')));
            } else if (opcode === 8) {
                socket.write(makeServerFrame(8, payload.subarray(0, 2)));
                socket.end();
            }
        });
    });
    await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
    const port = server.address().port;
    const result = await new Promise((resolve, reject) => {
        const ws = new WebSocket(`ws://127.0.0.1:${port}/chat`);
        const received = [];
        ws.onerror = (e) => reject(new Error(e.message || 'ws error'));
        ws.onopen = () => ws.send('hello-ws');
        ws.onmessage = (e) => {
            received.push(e.data);
            ws.close(1000, 'bye');
        };
        ws.onclose = (e) => resolve({ received, code: e.code, wasClean: e.wasClean, readyState: ws.readyState });
    });
    await new Promise((resolve) => server.close(resolve));
    return result;
});
"#,
        )],
    )
    .join("main.js");
    let answers = serve(entry, &[initialize(), run_command("ws", json!([]))]);
    let res = answers[1].as_ref().expect("ws probe answered");
    assert_eq!(res["received"], json!(["ws-echo:hello-ws"]), "{res}");
    assert_eq!(res["code"], json!(1000), "{res}");
    assert_eq!(res["wasClean"], json!(true), "{res}");
    assert_eq!(res["readyState"], json!(3), "{res}");
}

#[test]
fn fs_writev_and_readv_cover_sync_callback_and_filehandle() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        &[(
            "main.js",
            r#"
const fs = require('node:fs');
const fsp = require('node:fs/promises');
const path = require('node:path');

ggs.onRequest(async (_cmd, args) => {
    const dir = args[0];

    // 1. FileHandle.writev in append mode (Kimi Code minidb WAL group-commit pattern),
    //    including sliced subarrays with non-zero byteOffset and FileHandle.readv scatter.
    const walPath = path.join(dir, 'db.wal');
    const fh = await fsp.open(walPath, 'a+');
    const frameA = Buffer.from('__FRAME1__').subarray(2, 8); // "FRAME1"
    const frameB = Buffer.from('::FRAME2');
    const w1 = await fh.writev([frameA, frameB]);
    const w2 = await fh.writev([Buffer.from('::END')]);
    const wEmpty = await fh.writev([]);
    const rBuf1 = Buffer.alloc(6);
    const rBuf2 = Buffer.alloc(13);
    const rRes = await fh.readv([rBuf1, rBuf2], 0);
    await fh.close();

    // 2. Sync writevSync / readvSync with implicit cursor and explicit position.
    const syncPath = path.join(dir, 'sync.bin');
    const fd = fs.openSync(syncPath, 'w+');
    const sw1 = fs.writevSync(fd, [Buffer.from('hello '), Buffer.from('world')]);
    const sw2 = fs.writevSync(fd, [Buffer.from('!')]);
    const swPos = fs.writevSync(fd, [Buffer.from('GGS')], 6);
    const sr1 = Buffer.alloc(6);
    const sr2 = Buffer.alloc(6);
    const srBytes = fs.readvSync(fd, [sr1, sr2], 0);
    fs.closeSync(fd);

    // 3. Callback forms fs.writev / fs.readv.
    const cbPath = path.join(dir, 'cb.bin');
    const cbfd = fs.openSync(cbPath, 'w+');
    const cbWritten = await new Promise((resolve, reject) => {
        fs.writev(cbfd, [Buffer.from('ab'), Buffer.from('cde')], (err, n) => (err ? reject(err) : resolve(n)));
    });
    const cbA = Buffer.alloc(2);
    const cbB = Buffer.alloc(3);
    const cbRead = await new Promise((resolve, reject) => {
        fs.readv(cbfd, [cbA, cbB], 0, (err, n) => (err ? reject(err) : resolve(n)));
    });
    fs.closeSync(cbfd);

    // 4. Invalid argument rejection on FileHandle.writev.
    let badArgCode = null;
    const fhErr = await fsp.open(cbPath, 'a+');
    try {
        await fhErr.writev('not-an-array');
    } catch (e) {
        badArgCode = e.code;
    } finally {
        await fhErr.close();
    }

    return {
        walText: fs.readFileSync(walPath, 'utf8'),
        w1Bytes: w1.bytesWritten,
        w2Bytes: w2.bytesWritten,
        wEmptyBytes: wEmpty.bytesWritten,
        rBytes: rRes.bytesRead,
        rParts: [rBuf1.toString('utf8'), rBuf2.toString('utf8')],
        syncText: fs.readFileSync(syncPath, 'utf8'),
        sw1,
        sw2,
        swPos,
        srBytes,
        srParts: [sr1.toString('utf8'), sr2.toString('utf8')],
        cbWritten,
        cbRead,
        cbParts: [cbA.toString('utf8'), cbB.toString('utf8')],
        badArgCode,
    };
});
"#,
        )],
    )
    .join("main.js");
    let answers = serve(
        entry,
        &[
            initialize(),
            run_command("test", json!([tmp.path().display().to_string()])),
        ],
    );
    let res = answers[1].as_ref().expect("writev/readv test answered");
    assert_eq!(res["walText"], json!("FRAME1::FRAME2::END"), "{res}");
    assert_eq!(res["w1Bytes"], json!(14), "{res}");
    assert_eq!(res["w2Bytes"], json!(5), "{res}");
    assert_eq!(res["wEmptyBytes"], json!(0), "{res}");
    assert_eq!(res["rBytes"], json!(19), "{res}");
    assert_eq!(res["rParts"], json!(["FRAME1", "::FRAME2::END"]), "{res}");
    assert_eq!(res["syncText"], json!("hello GGSld!"), "{res}");
    assert_eq!(res["sw1"], json!(11), "{res}");
    assert_eq!(res["sw2"], json!(1), "{res}");
    assert_eq!(res["swPos"], json!(3), "{res}");
    assert_eq!(res["srBytes"], json!(12), "{res}");
    assert_eq!(res["srParts"], json!(["hello ", "GGSld!"]), "{res}");
    assert_eq!(res["cbWritten"], json!(5), "{res}");
    assert_eq!(res["cbRead"], json!(5), "{res}");
    assert_eq!(res["cbParts"], json!(["ab", "cde"]), "{res}");
    assert_eq!(res["badArgCode"], json!("ERR_INVALID_ARG_TYPE"), "{res}");
}
