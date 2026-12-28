//! Node compatibility for real extensions: timer handles, path semantics, file streams,
//! append-mode writes and multipart form bodies.

use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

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
            .filter(|byte| **byte == b'\n')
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

    fn consume(&mut self, amount: usize) {
        if amount > 0 {
            self.next += 1;
        }
    }
}

fn serve(entry: PathBuf) -> Vec<Result<Value, String>> {
    let requests = [
        json!({ "method": "initialize", "params": {
            "protocolVersion": "ggs-ext/1",
            "extensionId": "acme.timers",
            "extensionPath": "/nowhere",
            "workspaceFolders": [],
        }}),
        json!({ "method": "runCommand", "params": { "command": "probe", "args": [] } }),
    ];
    let lines = requests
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
    let mut answers = vec![None; requests.len()];
    for line in text.lines() {
        let Ok(wire) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(id) = wire.get("id").and_then(Value::as_u64) else {
            continue;
        };
        let error = wire["error"]["message"].as_str().map(str::to_owned);
        answers[(id - 1) as usize] = Some(match error {
            Some(message) => Err(message),
            None => Ok(wire.get("result").cloned().unwrap_or(Value::Null)),
        });
    }
    answers
        .into_iter()
        .map(|answer| answer.expect("every request answered"))
        .collect()
}

fn make_package(tmp: &Path, main: &str) -> PathBuf {
    let package = tmp.join("pkg");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("package.json"),
        r#"{"name":"timers","publisher":"acme","version":"1.0.0","main":"main.js"}"#,
    )
    .unwrap();
    std::fs::write(package.join("main.js"), main).unwrap();
    package.join("main.js")
}

#[test]
fn timer_handles_support_kimis_unref_and_clear_calls() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        r#"
module.exports = { dispatch: async () => {
    let intervalTicks = 0;
    let timeoutTicks = 0;
    let immediateTicks = 0;
    const interval = setInterval(() => { intervalTicks += 1; }, 2);
    const timeout = setTimeout(() => { timeoutTicks += 1; }, 1000);
    const immediate = setImmediate(() => { immediateTicks += 1; });
    const facts = {
        intervalUnref: interval.unref() === interval,
        intervalRef: interval.ref() === interval,
        intervalHasRef: interval.hasRef(),
        timeoutUnref: timeout.unref() === timeout,
        timeoutHasRef: timeout.hasRef() === false,
        immediateUnref: immediate.unref() === immediate,
        numericId: Number.isInteger(Number(timeout)),
    };
    clearInterval(interval);
    clearTimeout(timeout);
    await new Promise((resolve) => setTimeout(resolve, 20));
    facts.intervalTicks = intervalTicks;
    facts.timeoutTicks = timeoutTicks;
    facts.immediateTicks = immediateTicks;
    return facts;
} };
"#,
    );
    let answers = serve(entry);
    let result = answers[1].clone().expect("Node timer handles answer");
    for fact in [
        "intervalUnref",
        "intervalRef",
        "intervalHasRef",
        "timeoutUnref",
        "timeoutHasRef",
        "immediateUnref",
        "numericId",
    ] {
        assert_eq!(result[fact], json!(true), "{fact}: {result}");
    }
    assert_eq!(result["intervalTicks"], json!(0));
    assert_eq!(result["timeoutTicks"], json!(0));
    assert_eq!(result["immediateTicks"], json!(1));
}

#[test]
fn read_streams_support_kimis_async_iteration() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        r#"
const fs = require('fs');
const path = require('path');
module.exports = { dispatch: async () => {
    const chunks = [];
    for await (const chunk of fs.createReadStream(path.join(__dirname, 'data.jsonl'), { highWaterMark: 3 })) {
        chunks.push(chunk.toString());
    }
    let missing = '';
    try {
        for await (const chunk of fs.createReadStream(path.join(__dirname, 'missing.jsonl'))) void chunk;
    } catch (error) {
        missing = error.code;
    }
    let early = '';
    for await (const chunk of fs.createReadStream(path.join(__dirname, 'data.jsonl'), { highWaterMark: 3 })) {
        early = chunk.toString();
        break;
    }
    return { text: chunks.join(''), missing, early };
} };
"#,
    );
    std::fs::write(tmp.path().join("pkg/data.jsonl"), "one\ntwo\n").unwrap();
    let answers = serve(entry);
    let result = answers[1]
        .clone()
        .expect("async read-stream iteration answers");
    assert_eq!(result["text"], json!("one\ntwo\n"));
    assert_eq!(result["missing"], json!("ENOENT"));
    assert_eq!(result["early"], json!("one"));
}

/// Kimi Code 0.11's checksum chunk opens its ESM main with
/// `import { ReadStream, fstatSync, lstatSync } from "node:fs"` and asks
/// `body instanceof ReadStream`. An ESM named import is an export check over the
/// builtin surface's own keys, so before the classes were exports the whole graph
/// failed to link — "could not find export 'ReadStream'" — and the extension's
/// activation died before it registered a single command (the plugin would not open).
#[test]
fn esm_fs_imports_bind_kimis_stream_classes() {
    let tmp = tempfile::tempdir().unwrap();
    let package = tmp.path().join("pkg");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("package.json"),
        r#"{"name":"esmfs","publisher":"acme","version":"1.0.0","type":"module","main":"main.js"}"#,
    )
    .unwrap();
    std::fs::write(
        package.join("main.js"),
        r#"
import { ReadStream, WriteStream, FileReadStream, FileWriteStream, fstatSync, lstatSync } from 'node:fs';
import fs from 'node:fs';
import path from 'path';
export async function dispatch() {
    const file = path.join(import.meta.dirname, 'data.jsonl');
    const chunks = [];
    for await (const chunk of fs.createReadStream(file, { highWaterMark: 3 })) {
        chunks.push(chunk.toString());
    }
    let classRead = '';
    for await (const chunk of new fs.ReadStream(file, { highWaterMark: 3 })) {
        classRead += chunk.toString();
    }
    return {
        created: fs.createReadStream(file) instanceof ReadStream,
        constructed: classRead,
        legacyAliases: FileReadStream === ReadStream && FileWriteStream === WriteStream,
        classes: typeof ReadStream === 'function' && typeof WriteStream === 'function',
        fdStats: typeof fstatSync === 'function' && typeof lstatSync === 'function',
        text: chunks.join(''),
    };
}
"#,
    )
    .unwrap();
    std::fs::write(package.join("data.jsonl"), "one\ntwo\n").unwrap();
    let answers = serve(package.join("main.js"));
    let result = answers[1]
        .clone()
        .expect("the ESM graph links and dispatch answers");
    assert_eq!(result["created"], json!(true), "factory streams answer instanceof: {result}");
    assert_eq!(result["constructed"], json!("one\ntwo\n"), "new ReadStream reads: {result}");
    assert_eq!(result["legacyAliases"], json!(true), "{result}");
    assert_eq!(result["classes"], json!(true), "{result}");
    assert_eq!(result["fdStats"], json!(true), "{result}");
    assert_eq!(result["text"], json!("one\ntwo\n"));
}

/// Kimi Code 0.11.4's entry opens with `import { constants as constants$1 } from
/// "node:buffer"` and reads `constants$1.MAX_STRING_LENGTH` as the ceiling of an MCP
/// server's stdio message — the config schema's `.max()` and the read buffer's range
/// check. A named ESM import is an export check over the builtin's own keys, so before
/// `constants` was one the whole graph failed to link — "could not find export
/// `constants`" — and every start died in activation before a command registered (the
/// plugin would not open, 2026-12-28). The members have to be real numbers too: an
/// `undefined` ceiling is a schema that refuses every setting.
#[test]
fn esm_buffer_import_binds_kimis_constants() {
    let tmp = tempfile::tempdir().unwrap();
    let package = tmp.path().join("pkg");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("package.json"),
        r#"{"name":"esmbuffer","publisher":"acme","version":"1.0.0","type":"module","main":"main.js"}"#,
    )
    .unwrap();
    std::fs::write(
        package.join("main.js"),
        r#"
import { constants, kMaxLength } from 'node:buffer';
import { createRequire } from 'node:module';
import buffer from 'node:buffer';
const require = createRequire(import.meta.url);
export async function dispatch() {
    const DEFAULT_MAX_STDIO_MESSAGE_BYTES = 33554432;
    const MAX_STDIO_MESSAGE_BYTES = constants.MAX_STRING_LENGTH;
    // the bundle's own range check (StdioReadBuffer's constructor)
    const accepts = (limit) => Number.isSafeInteger(limit) && limit >= 1 && limit <= MAX_STDIO_MESSAGE_BYTES;
    return {
        linked: typeof constants === 'object' && constants !== null,
        buffer: typeof buffer.Buffer === 'function' && buffer.Buffer === Buffer,
        maxLength: constants.MAX_LENGTH,
        maxStringLength: constants.MAX_STRING_LENGTH,
        sharesKMaxLength: constants.MAX_LENGTH === kMaxLength && kMaxLength === buffer.kMaxLength,
        stringUnderBuffer: constants.MAX_STRING_LENGTH < constants.MAX_LENGTH,
        sameObject: buffer.constants === constants && require('node:buffer').constants === constants,
        ownEnumerable: Object.keys(buffer).includes('constants'),
        acceptsDefault: accepts(DEFAULT_MAX_STDIO_MESSAGE_BYTES),
        refusesZero: !accepts(0),
        refusesFraction: !accepts(33554432.5),
    };
}
"#,
    )
    .unwrap();
    let answers = serve(package.join("main.js"));
    let result = answers[1]
        .clone()
        .expect("the ESM graph links and dispatch answers");
    assert_eq!(result["linked"], json!(true), "{result}");
    assert_eq!(result["buffer"], json!(true), "{result}");
    assert_eq!(result["maxLength"], json!(2_147_483_647u64), "{result}");
    assert_eq!(result["maxStringLength"], json!(536_870_888u64), "{result}");
    for fact in [
        "sharesKMaxLength",
        "stringUnderBuffer",
        "sameObject",
        "ownEnumerable",
        "acceptsDefault",
        "refusesZero",
        "refusesFraction",
    ] {
        assert_eq!(result[fact], json!(true), "{fact}: {result}");
    }
}

/// Kimi Code's minidb re-verifies every `db.lock` holder through
/// `process.kill(pid, 0)` — alive answers true, a dead pid answers an ESRCH-coded
/// error — and treats an unanswerable probe as "alive". Before `process.kill`
/// existed the probe threw a TypeError whose error carried no code, every lock read
/// as dead, competing processes took each other's shards over, and the interleaved
/// writes corrupted the store the chat session opens (the chat dead-ending on the
/// poisoned query store, 2026-12-05). The probe must answer Node's way.
#[test]
fn process_kill_probes_liveness_the_way_lock_files_ask() {
    let tmp = tempfile::tempdir().unwrap();
    let package = tmp.path().join("pkg");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("package.json"),
        r#"{"name":"killprobe","publisher":"acme","version":"1.0.0","main":"main.js"}"#,
    )
    .unwrap();
    std::fs::write(
        package.join("main.js"),
        r#"
module.exports.dispatch = async () => {
    // Signal 0 on a live pid: true. On a pid that cannot exist: an ESRCH-coded error.
    const alive = process.kill(process.pid, 0);
    let esrch = false;
    try { process.kill(process.pid + 10000000, 0); }
    catch (e) { esrch = e.code === 'ESRCH' && typeof e.errno === 'number' && e.syscall === 'kill'; }
    // A named signal reaches a real child (never this process - TerminateProcess here
    // would end the test run before it reports).
    const cp = require('child_process');
    const child = process.platform === 'win32'
        ? cp.spawn('cmd.exe', ['/c', 'timeout', '/t', '30'], { stdio: 'ignore' })
        : cp.spawn('sleep', ['30'], { stdio: 'ignore' });
    const killed = process.kill(child.pid, 'SIGKILL');
    await new Promise((resolve) => child.on('exit', resolve));
    return { alive, esrch, killed };
};
"#,
    )
    .unwrap();
    let answers = serve(package.join("main.js"));
    let result = answers[1].clone().expect("the dispatch answers");
    assert_eq!(result["alive"], json!(true), "signal 0 on a live pid answers true: {result}");
    assert_eq!(result["esrch"], json!(true), "a dead pid answers Node's ESRCH shape: {result}");
    assert_eq!(result["killed"], json!(true), "a named signal reaches a real child: {result}");
}

#[test]
fn relative_paths_match_node_for_session_workdir_checks() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        r#"
const path = require('path');
module.exports = { dispatch: () => ({
    same: path.relative('/tmp/root', '/tmp/root'),
    child: path.relative('/tmp/root', '/tmp/root/session'),
    parent: path.relative('/tmp/root/session', '/tmp/root'),
}) };
"#,
    );
    let answers = serve(entry);
    let result = answers[1].clone().expect("path.relative answers");
    assert_eq!(result["same"], json!(""));
    assert_eq!(result["child"], json!("session"));
    assert_eq!(result["parent"], json!(".."));
}

#[test]
fn resolve_anchors_rootless_absolute_paths_on_the_cwd_drive() {
    // Node's win32 resolve gives `/x` the working directory's drive. Resolving against
    // git's `/c/...`-style bases used to answer without the drive letter - a path the
    // OS could not open (2026-12-07, the js_bench path-ops consistency mismatch).
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        r#"
const path = require('path');
module.exports = { dispatch: () => ({
    anchored: path.resolve('/home/user/proj', '../sibling/x.txt'),
    joinStaysBare: path.join('/a', 'b'),
}) };
"#,
    );
    let answers = serve(entry);
    let result = answers[1].clone().expect("path.resolve answers");
    let anchored = result["anchored"].as_str().unwrap().to_owned();
    let cwd = std::env::current_dir().unwrap().display().to_string();
    let drive = cwd.get(..2).filter(|head| head.ends_with(':')).map(|head| head.to_owned());
    if let Some(drive) = drive {
        assert!(
            anchored.starts_with(&drive),
            "resolve answers under the cwd drive: {anchored}"
        );
    }
    assert!(
        anchored.replace('/', "\\").ends_with("\\home\\user\\sibling\\x.txt"),
        "{anchored}"
    );
    assert_eq!(
        result["joinStaysBare"],
        json!(if cfg!(windows) { "\\a\\b" } else { "/a/b" })
    );
}

#[test]
fn file_handle_write_file_honors_append_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        r#"
const fs = require('fs');
const path = require('path');
module.exports = { dispatch: async () => {
    const file = path.join(__dirname, 'wire.jsonl');
    fs.writeFileSync(file, 'one\n');
    const first = await fs.promises.open(file, 'a');
    await first.writeFile('two\n');
    await first.close();
    const second = await fs.promises.open(file, 'a');
    await second.writeFile(Buffer.from('three\n'));
    await second.close();
    return { text: fs.readFileSync(file, 'utf8') };
} };
"#,
    );
    let answers = serve(entry);
    let result = answers[1].clone().expect("append-mode writeFile answers");
    assert_eq!(result["text"], json!("one\ntwo\nthree\n"));
}

#[test]
fn form_data_supports_sdk_capability_probes_and_multipart_bodies() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        r#"
module.exports = { dispatch: async () => {
    const form = new FormData();
    form.append('alpha', 'one');
    form.append('alpha', 'two');
    form.append('upload', new File(['abc'], 'a.txt', { type: 'text/plain' }));
    const alpha = form.getAll('alpha').join('|');
    const first = form.get('alpha');
    form.set('alpha', 'last');
    const updated = form.get('alpha');
    const tag = form[Symbol.toStringTag];
    const entries = [...form].length;
    form.delete('alpha');
    const response = new Response(form);
    const body = await response.text();
    const request = new Request('http://localhost/upload', { method: 'POST', body: form });
    return {
        tag,
        alpha,
        first,
        updated,
        entries,
        removed: !form.has('alpha'),
        responseType: response.headers.get('content-type'),
        requestType: request.headers.get('content-type'),
        body,
        stringified: form.toString() === body,
    };
} };
"#,
    );
    let answers = serve(entry);
    let result = answers[1]
        .clone()
        .expect("FormData and multipart bodies answer");
    assert_eq!(result["tag"], json!("FormData"));
    assert_eq!(result["alpha"], json!("one|two"));
    assert_eq!(result["first"], json!("one"));
    assert_eq!(result["updated"], json!("last"));
    assert_eq!(result["entries"], json!(2));
    assert_eq!(result["removed"], json!(true));
    assert_eq!(result["stringified"], json!(false));
    assert_eq!(result["responseType"], result["requestType"]);
    let content_type = result["responseType"].as_str().unwrap();
    assert!(content_type.starts_with("multipart/form-data; boundary="));
    let body = result["body"].as_str().unwrap();
    assert!(body.contains("name=\"upload\"; filename=\"a.txt\""));
    assert!(body.contains("Content-Type: text/plain"));
    assert!(body.contains("abc"));
}

#[test]
fn json_stringify_serializes_class_instances_from_their_own_storage() {
    // The AI chat backends' payloads are class instances; their prototype chains are
    // clean (data properties only, no `toJSON`), so the fast writer reads them
    // directly — byte-identical to the generic serializer, without its per-property
    // `Get` walk. Every escape hatch keeps the spec shape.
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        r#"
module.exports = { dispatch: async () => {
    class Message { constructor(role, text) { this.role = role; this.text = text; } send() {} }
    class Base { constructor() { this.a = 1; } }
    class Mid extends Base { constructor() { super(); this.b = 2; } mid() {} }
    class Leaf extends Mid { constructor() { super(); this.c = 3; } leaf() {} }
    class WithToJSON { constructor() { this.a = 1; } toJSON() { return { picked: true }; } }
    class WithGetter { constructor() { this.v = 7; } get doubled() { return this.v * 2; } }
    class List extends Array {}
    const list = new List(); list.push(1, 'x');
    const sparse = new List(); sparse.length = 3; sparse[2] = 'end';
    const bare = new Bare2(); bare.x = undefined; bare.y = function () {};
    function Bare2() {}
    return {
        message: JSON.stringify(new Message('user', 'hi')),
        deep: JSON.stringify(new Leaf()),
        mixed: JSON.stringify({ items: [new Message('u', 'i')], ok: true }),
        arraySubclass: JSON.stringify(list),
        toJSONClass: JSON.stringify({ w: new WithToJSON() }),
        getterClass: JSON.stringify({ inner: new WithGetter() }),
        sparseSubclass: JSON.stringify(sparse),
        omitted: JSON.stringify({ w: bare }),
        plainUnchanged: JSON.stringify({ b: 1, a: 2, 1: 'x', '-3': true, 0.5: null }),
    };
} };
"#,
    );
    let answers = serve(entry);
    let result = answers[1]
        .clone()
        .expect("JSON.stringify class-instance answer");
    assert_eq!(result["message"], json!(r#"{"role":"user","text":"hi"}"#));
    assert_eq!(result["deep"], json!(r#"{"a":1,"b":2,"c":3}"#));
    assert_eq!(result["mixed"], json!(r#"{"items":[{"role":"u","text":"i"}],"ok":true}"#));
    assert_eq!(result["arraySubclass"], json!(r#"[1,"x"]"#));
    // The sparse Array subclass falls back to the generic path: holes read as null.
    assert_eq!(result["sparseSubclass"], json!(r#"[null,null,"end"]"#));
    assert_eq!(result["toJSONClass"], json!(r#"{"w":{"picked":true}}"#));
    assert_eq!(result["getterClass"], json!(r#"{"inner":{"v":7}}"#));
    assert_eq!(result["omitted"], json!(r#"{"w":{}}"#));
    assert_eq!(
        result["plainUnchanged"],
        json!(r#"{"1":"x","b":1,"a":2,"-3":true,"0.5":null}"#)
    );
}

#[test]
fn truncate_lengths_refuse_what_node_refuses() {
    // A NaN, fractional or negative length is Node's ERR_OUT_OF_RANGE; read as
    // `Number(len) || 0` before, a NaN length emptied the file and `4.9` read as 4.
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        r#"
const fs = require('fs');
const path = require('path');
module.exports = { dispatch: async () => {
    const file = path.join(__dirname, 'len.txt');
    fs.writeFileSync(file, '0123456789');
    const facts = {};
    for (const [name, len] of [['nan', NaN], ['fraction', 4.9], ['negative', -1]]) {
        try { fs.truncateSync(file, len); facts[name] = 'accepted'; }
        catch (error) { facts[name] = error.code; }
        try { await fs.promises.truncate(file, len); facts[name + 'Promised'] = 'accepted'; }
        catch (error) { facts[name + 'Promised'] = error.code; }
    }
    facts.afterRefusals = fs.readFileSync(file, 'utf8');
    fs.truncateSync(file, 4);
    facts.shrunk = fs.readFileSync(file, 'utf8');
    fs.truncateSync(file);
    facts.defaultEmpty = fs.readFileSync(file, 'utf8');
    const fd = fs.openSync(file, 'w');
    fs.writeSync(fd, 'abcdef');
    fs.ftruncateSync(fd, 3);
    facts.fdShrunk = fs.readFileSync(file, 'utf8');
    fs.closeSync(fd);
    return facts;
} };
"#,
    );
    let answers = serve(entry);
    let result = answers[1].clone().expect("truncate lengths answer");
    for fact in [
        "nan",
        "fraction",
        "negative",
        "nanPromised",
        "fractionPromised",
        "negativePromised",
    ] {
        assert_eq!(result[fact], json!("ERR_OUT_OF_RANGE"), "{fact}: {result}");
    }
    assert_eq!(result["afterRefusals"], json!("0123456789"));
    assert_eq!(result["shrunk"], json!("0123"));
    assert_eq!(result["defaultEmpty"], json!(""));
    assert_eq!(result["fdShrunk"], json!("abc"));
}

#[test]
fn noble_sha256_accelerated_in_cjs_and_esm_and_intl_callable() {
    // Shared @noble/hashes-shaped HashMD + SHA2_32B implementation exercised in both CJS
    // and ESM (including minified `!1` form) against native `crypto.createHash`, plus
    // ECMA-402 callable-without-new Intl constructors.
    let noble_body = r#"
const SHA256_IV = Uint32Array.from([
    1779033703, 3144134277, 1013904242, 2773480762,
    1359893119, 2600822924, 528734635, 1541459225
]);
const SHA224_IV = Uint32Array.from([
    3238371032, 914150663, 812702999, 4144912697,
    4290775857, 1750603025, 1694076839, 3204075428
]);
const SHA256_K = Uint32Array.from([
    1116352408, 1899447441, 3049323471, 3921009573, 961987163, 1508970993, 2453635748, 2870763221,
    3624381080, 310598401, 607225278, 1426881987, 1925078388, 2162078206, 2614888103, 3248222580,
    3835390401, 4022224774, 264347078, 604807628, 770255983, 1249150122, 1555081692, 1996064986,
    2554220882, 2821834349, 2952996808, 3210313671, 3336571891, 3584528711, 113926993, 338241895,
    666307205, 773529912, 1294757372, 1396182291, 1695183700, 1986661051, 2177026350, 2456956037,
    2730485921, 2820302411, 3259730800, 3345764771, 3516065817, 3600352804, 4094571909, 275423344,
    430227734, 506948616, 659060556, 883997877, 958139571, 1322822218, 1537002063, 1747873779,
    1955562222, 2024104815, 2227730452, 2361852424, 2428436474, 2756734187, 3204031479, 3329325298
]);
const SHA256_W = new Uint32Array(64);
const rotr = (w, s) => (w << (32 - s)) | (w >>> s);
const Chi = (a, b, c) => (a & b) ^ (~a & c);
const Maj = (a, b, c) => (a & b) ^ (a & c) ^ (b & c);
const createView = (arr) => new DataView(arr.buffer, arr.byteOffset, arr.byteLength);
function setU64(view, off, n, le) {
    view.setUint32(off, le ? (n >>> 0) : ((n / 2 ** 32) | 0), le);
    view.setUint32(off + 4, le ? ((n / 2 ** 32) | 0) : (n >>> 0), le);
}
class HashMD {
    blockLen; outputLen; padOffset; isLE; buffer; view;
    finished = !1; length = 0; pos = 0; destroyed = !1;
    constructor(blockLen, outputLen, padOffset, isLE) {
        this.blockLen = blockLen; this.outputLen = outputLen;
        this.padOffset = padOffset; this.isLE = isLE;
        this.buffer = new Uint8Array(blockLen);
        this.view = createView(this.buffer);
    }
    update(data) {
        if (this.destroyed || this.finished) throw new Error('Hash already finalized');
        if (!(data instanceof Uint8Array)) throw new TypeError('expected Uint8Array');
        const { view, buffer, blockLen } = this;
        const len = data.length;
        for (let pos = 0; pos < len;) {
            const take = Math.min(blockLen - this.pos, len - pos);
            if (take === blockLen) {
                const dv = createView(data);
                for (; blockLen <= len - pos; pos += blockLen) this.process(dv, pos);
                continue;
            }
            buffer.set(pos === 0 && take === len ? data : data.subarray(pos, pos + take), this.pos);
            this.pos += take;
            pos += take;
            if (this.pos === blockLen) {
                this.process(view, 0);
                this.pos = 0;
            }
        }
        this.length += data.length;
        return this;
    }
    digestInto(out) {
        if (this.destroyed || this.finished) throw new Error('Hash already finalized');
        this.finished = true;
        const { buffer, view, blockLen, isLE } = this;
        let { pos } = this;
        buffer[pos++] = 128;
        buffer.fill(0, pos);
        if (this.padOffset > blockLen - pos) {
            this.process(view, 0);
            buffer.fill(0);
        }
        setU64(view, blockLen - 8, this.length * 8, isLE);
        this.process(view, 0);
        const oview = out === buffer ? view : createView(out);
        const outLen = this.outputLen / 4;
        const state = this.get();
        for (let i = 0; i < outLen; i++) oview.setUint32(4 * i, state[i], isLE);
    }
    digest() {
        const { buffer, outputLen } = this;
        this.digestInto(buffer);
        const res = buffer.slice(0, outputLen);
        this.destroy();
        return res;
    }
    _cloneInto(to) {
        (to ||= new this.constructor()).set(...this.get());
        to.destroyed = this.destroyed; to.finished = this.finished;
        to.length = this.length; to.pos = this.pos;
        if (this.pos) to.buffer.set(this.buffer);
        return to;
    }
    clone() { return this._cloneInto(); }
}
class SHA2_32B extends HashMD {
    A = 0; B = 0; C = 0; D = 0; E = 0; F = 0; G = 0; H = 0;
    constructor(outputLen, IV) {
        super(64, outputLen, 8, !1);
        this.A = IV[0]|0; this.B = IV[1]|0; this.C = IV[2]|0; this.D = IV[3]|0;
        this.E = IV[4]|0; this.F = IV[5]|0; this.G = IV[6]|0; this.H = IV[7]|0;
    }
    get() { return [this.A, this.B, this.C, this.D, this.E, this.F, this.G, this.H]; }
    set(A,B,C,D,E,F,G,H) {
        this.A=A|0; this.B=B|0; this.C=C|0; this.D=D|0;
        this.E=E|0; this.F=F|0; this.G=G|0; this.H=H|0;
    }
    process(view, offset) {
        for (let i = 0; i < 16; i++, offset += 4) SHA256_W[i] = view.getUint32(offset, false);
        for (let i = 16; i < 64; i++) {
            const W15 = SHA256_W[i - 15], W2 = SHA256_W[i - 2];
            const s0 = rotr(W15, 7) ^ rotr(W15, 18) ^ (W15 >>> 3);
            const s1 = rotr(W2, 17) ^ rotr(W2, 19) ^ (W2 >>> 10);
            SHA256_W[i] = (s1 + SHA256_W[i - 7] + s0 + SHA256_W[i - 16]) | 0;
        }
        let { A, B, C, D, E, F, G, H } = this;
        for (let i = 0; i < 64; i++) {
            const T1 = (H + (rotr(E, 6) ^ rotr(E, 11) ^ rotr(E, 25)) + Chi(E, F, G) + SHA256_K[i] + SHA256_W[i]) | 0;
            const T2 = ((rotr(A, 2) ^ rotr(A, 13) ^ rotr(A, 22)) + Maj(A, B, C)) | 0;
            H=G; G=F; F=E; E=(D+T1)|0; D=C; C=B; B=A; A=(T1+T2)|0;
        }
        this.set((A+this.A)|0,(B+this.B)|0,(C+this.C)|0,(D+this.D)|0,(E+this.E)|0,(F+this.F)|0,(G+this.G)|0,(H+this.H)|0);
    }
    destroy() { this.destroyed = true; this.set(0,0,0,0,0,0,0,0); }
}
class SHA256 extends SHA2_32B { constructor() { super(32, SHA256_IV); } }
class SHA224 extends SHA2_32B { constructor() { super(28, SHA224_IV); } }
const toHex = (u8) => Array.from(u8, (b) => b.toString(16).padStart(2, '0')).join('');
function runChecks() {
    const enc = new TextEncoder();
    const empty = toHex(new SHA256().update(new Uint8Array(0)).digest());
    const abc = toHex(new SHA256().update(enc.encode('abc')).digest());
    const exact64 = toHex(new SHA256().update(enc.encode('a'.repeat(64))).digest());
    const exact64Native = crypto.createHash('sha256').update('a'.repeat(64)).digest('hex');

    // Multi-chunk streaming crossing 64B and 128B boundaries + clone + digestInto
    const h = new SHA256();
    const part1 = enc.encode('x'.repeat(70));
    const part2 = enc.encode('y'.repeat(200));
    const part3 = enc.encode('z'.repeat(130));
    h.update(part1);
    const cloned = h.clone();
    h.update(part2).update(part3);
    const outBuf = new Uint8Array(32);
    h.digestInto(outBuf);
    const streamed = toHex(outBuf);
    const streamedNative = crypto.createHash('sha256').update('x'.repeat(70) + 'y'.repeat(200) + 'z'.repeat(130)).digest('hex');
    const clonedHex = toHex(cloned.update(part2).digest());
    const clonedNative = crypto.createHash('sha256').update('x'.repeat(70) + 'y'.repeat(200)).digest('hex');

    // Large 200KB payload (both SHA-256 and SHA-224)
    const big = new Uint8Array(200 * 1024);
    for (let i = 0; i < big.length; i++) big[i] = (i * 31) & 0xff;
    const big256 = toHex(new SHA256().update(big).digest());
    const big256Native = crypto.createHash('sha256').update(big).digest('hex');
    const empty224 = toHex(new SHA224().update(new Uint8Array(0)).digest());
    const big224 = toHex(new SHA224().update(big).digest());
    const big224Native = crypto.createHash('sha224').update(big).digest('hex');

    // Error paths
    let badInputErr = false;
    try { new SHA256().update('not-uint8array'); } catch { badInputErr = true; }
    let finalizedErr = false;
    try { h.update(new Uint8Array(1)); } catch { finalizedErr = true; }

    // Intl callable without `new`
    const dtf = Intl.DateTimeFormat();
    const nf = Intl.NumberFormat();
    const col = Intl.Collator();
    return {
        empty, abc, exact64Match: exact64 === exact64Native,
        streamedMatch: streamed === streamedNative,
        clonedMatch: clonedHex === clonedNative,
        big256Match: big256 === big256Native,
        empty224,
        big224Match: big224 === big224Native,
        badInputErr, finalizedErr,
        intlTz: typeof dtf.resolvedOptions().timeZone === 'string' && dtf instanceof Intl.DateTimeFormat,
        intlNf: nf.format(1234) === '1,234' && nf instanceof Intl.NumberFormat,
        intlCol: col.compare('a', 'b') === -1 && col instanceof Intl.Collator,
    };
}
"#;

    // 1. CommonJS
    let tmp_cjs = tempfile::tempdir().unwrap();
    let cjs_src = format!("const crypto = require('crypto');\n{noble_body}\nmodule.exports = {{ dispatch: async () => runChecks() }};\n");
    let entry_cjs = make_package(tmp_cjs.path(), &cjs_src);
    let cjs_answers = serve(entry_cjs);
    let cjs_res = cjs_answers[1].clone().expect("CJS noble sha256 answer");

    // 2. ESM
    let tmp_esm = tempfile::tempdir().unwrap();
    let pkg_esm = tmp_esm.path().join("pkg");
    std::fs::create_dir_all(&pkg_esm).unwrap();
    std::fs::write(
        pkg_esm.join("package.json"),
        r#"{"name":"esmnoble","publisher":"acme","version":"1.0.0","type":"module","main":"main.js"}"#,
    )
    .unwrap();
    let esm_src = format!("import crypto from 'node:crypto';\n{noble_body}\nexport async function dispatch() {{ return runChecks(); }}\n");
    std::fs::write(pkg_esm.join("main.js"), esm_src).unwrap();
    let esm_answers = serve(pkg_esm.join("main.js"));
    let esm_res = esm_answers[1].clone().expect("ESM noble sha256 answer");

    for (label, res) in [("CJS", cjs_res), ("ESM", esm_res)] {
        assert_eq!(
            res["empty"],
            json!("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
            "{label}: {res}"
        );
        assert_eq!(
            res["abc"],
            json!("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
            "{label}: {res}"
        );
        assert_eq!(
            res["empty224"],
            json!("d14a028c2a3a2bc9476102bb288234c415a2b01f828ea62ac5b3e42f"),
            "{label}: {res}"
        );
        for key in [
            "exact64Match",
            "streamedMatch",
            "clonedMatch",
            "big256Match",
            "big224Match",
            "badInputErr",
            "finalizedErr",
            "intlTz",
            "intlNf",
            "intlCol",
        ] {
            assert_eq!(res[key], json!(true), "{label} {key}: {res}");
        }
    }
}

#[test]
fn primitive_string_ic_fast_iterators_and_typed_arrays_in_boa() {
    let tmp = tempfile::tempdir().unwrap();
    let entry = make_package(
        tmp.path(),
        r#"
module.exports = { dispatch: async () => {
    const s = "a\uD83D\uDE00b";
    Object.defineProperty(String.prototype, "__testTag", {
        get() { "use strict"; return typeof this + ":" + this.length; },
        configurable: true,
    });
    Object.defineProperty(String.prototype, "__testTagSloppy", {
        get() { return typeof this + ":" + this.length; },
        configurable: true,
    });
    const loopChars = [];
    for (const ch of "a\u00FF\u4E2D\uD83D\uDE00") loopChars.push(ch);

    const origStrNext = Object.getPrototypeOf(""[Symbol.iterator]()).next;
    const patchedChars = [];
    Object.getPrototypeOf(""[Symbol.iterator]()).next = function() {
        const r = origStrNext.call(this);
        return r.done ? r : { value: r.value + "!", done: false };
    };
    try {
        for (const ch of "xy") patchedChars.push(ch);
    } finally {
        Object.getPrototypeOf(""[Symbol.iterator]()).next = origStrNext;
    }

    let denseSum = 0;
    for (const v of [10, 20, 30]) denseSum += v;
    const sparseVals = [];
    for (const v of [1, , 3]) sparseVals.push(v === undefined ? "U" : String(v));
    const shrinkArr = [1, 2, 3, 4];
    const shrunkVals = [];
    for (const v of shrinkArr) {
        shrunkVals.push(v);
        if (v === 2) shrinkArr.length = 2;
    }

    const u8 = new Uint8Array([1, 2, 3]);
    u8[1] = 260;
    u8[5] = 99;
    u8[-1] = 77;
    const i32 = new Int32Array(3);
    i32[0] = -123456;
    i32[1] = { valueOf() { return 42; } };
    const f64 = new Float64Array(2);
    f64[0] = 3.5;
    const u8c = new Uint8ClampedArray(2);
    u8c[0] = 300;
    u8c[1] = 2.6;

    // A discarded out-of-bounds write still costs the value's ToNumber (the spec converts
    // before the index validation; the fast write must bail to the slow path for it).
    const oobTa = new Uint8Array(2);
    let oobCoercions = 0;
    oobTa[9] = { valueOf() { oobCoercions += 1; return 3; } };

    const tag = s.__testTag;
    const tagSloppy = s.__testTagSloppy;
    delete String.prototype.__testTag;
    delete String.prototype.__testTagSloppy;
    return {
        len: s.length,
        cp: s.codePointAt(1),
        slice: s.slice(1, 3),
        idx0: s["0"],
        tag,
        tagSloppy,
        loopChars: loopChars.join("|"),
        patchedChars: patchedChars.join(","),
        denseSum,
        sparseVals: sparseVals.join(","),
        shrunkVals: shrunkVals.join(","),
        u8_1: u8[1],
        u8_5: u8[5] === undefined,
        u8_neg: u8[-1] === undefined,
        i32_0: i32[0],
        i32_1: i32[1],
        f64_0: f64[0],
        u8c_0: u8c[0],
        u8c_1: u8c[1],
        oobWriteCoercions: oobCoercions,
    };
} };
"#,
    );
    let answers = serve(entry);
    let r = answers[1].clone().expect("string/iter/typedarray answer");
    assert_eq!(r["len"], json!(4));
    assert_eq!(r["cp"], json!(0x1F600));
    assert_eq!(r["slice"], json!("\u{1F600}"));
    assert_eq!(r["idx0"], json!("a"));
    assert_eq!(r["tag"], json!("string:4"));
    assert_eq!(r["tagSloppy"], json!("object:4"));
    assert_eq!(r["loopChars"], json!("a|\u{00FF}|\u{4E2D}|\u{1F600}"));
    assert_eq!(r["patchedChars"], json!("x!,y!"));
    assert_eq!(r["denseSum"], json!(60));
    assert_eq!(r["sparseVals"], json!("1,U,3"));
    assert_eq!(r["shrunkVals"], json!("1,2"));
    assert_eq!(r["u8_1"], json!(4));
    assert_eq!(r["u8_5"], json!(true));
    assert_eq!(r["u8_neg"], json!(true));
    assert_eq!(r["i32_0"], json!(-123456));
    assert_eq!(r["i32_1"], json!(42));
    assert_eq!(r["f64_0"], json!(3.5));
    assert_eq!(r["u8c_0"], json!(255));
    assert_eq!(r["u8c_1"], json!(3));
    assert_eq!(
        r["oobWriteCoercions"],
        json!(1),
        "a discarded OOB write still runs the value's ToNumber: {r}"
    );
}
