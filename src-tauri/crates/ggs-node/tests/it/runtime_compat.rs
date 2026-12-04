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
