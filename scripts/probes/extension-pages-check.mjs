// The Kimi / Antigravity / Office page harness: launch the real app under tauri dev
// with an isolated HOME and extension store, then drive dev/dev-harness.html?pages=1.
// Every contributed command is classified and every custom editor opens a real sample.
// Account sign-in, paid activation and real model conversations remain explicit skips.
//
//   node scripts/probes/extension-pages-check.mjs [--timeout 900] [--keep]
//
// Darwin/Linux only (process groups; Windows has the CDP live probes).

import { spawn, spawnSync } from 'node:child_process';
import { appendFileSync, cpSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const appDir = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const args = process.argv.slice(2);
const flag = (name, fallback) => (args.includes(name) ? args[args.indexOf(name) + 1] : fallback);
const timeoutSec = Number(flag('--timeout', '900'));
const only = flag('--only', '');
const noPrepare = args.includes('--no-prepare');
const keep = args.includes('--keep');
const runId = `${Date.now()}-${process.pid}`;
const sandbox = join(appDir, 'target', 'studio', `extension-pages-sandbox-${process.pid}`);
const home = join(sandbox, 'home');
const ggsHome = join(sandbox, 'ggs-home');
const workspace = join(tmpdir(), `ggs-extension-pages-${process.pid}`);
const reportFile = join(sandbox, 'report.json');
const tauriLog = join(sandbox, 'tauri-dev.log');
const packages = [
	'moonshot-ai.kimi-code',
	'google.google-antigravity',
	'cweijan.vscode-office',
	'Anthropic.claude-code',
	'neophack.git-graph-rs',
	'ggs.ggs-remote'
];
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const log = (line) => console.log(line);

rmSync(sandbox, { recursive: true, force: true });
rmSync(workspace, { recursive: true, force: true });
mkdirSync(join(ggsHome, 'extensions'), { recursive: true });
mkdirSync(home, { recursive: true });
mkdirSync(workspace, { recursive: true });
writeFileSync(tauriLog, `extension pages check ${new Date().toISOString()}\n`);

const extensionRoot = join(homedir(), '.ggs', 'extensions');
for (const id of packages) {
	const source = readdirSync(extensionRoot).find((name) => name.startsWith(`${id}-`));
	if (!source) throw new Error(`${id} is not installed under ${extensionRoot}`);
	cpSync(join(extensionRoot, source), join(ggsHome, 'extensions', source), { recursive: true });
	log(`[sandbox] copied ${source}`);
}
// Reuse only the Antigravity executable. Its configuration, credentials and app data stay
// in the isolated HOME; no real account is visible to the extension.
const agy = join(homedir(), '.gemini', 'bin', 'agy');
if (existsSync(agy)) {
	mkdirSync(join(home, '.gemini', 'bin'), { recursive: true });
	symlinkSync(agy, join(home, '.gemini', 'bin', 'agy'));
	log('[sandbox] Antigravity uses the installed agy binary with isolated state');
}

writeFileSync(join(workspace, 'sample.ts'), 'export const answer = 42;\n');
writeFileSync(join(workspace, 'sample.md'), '# Office harness\n\nA **real** Markdown document.\n');
writeFileSync(join(workspace, 'sample.csv'), 'name,value\nalpha,1\nbeta,2\n');
writeFileSync(join(workspace, 'sample.html'), '<!doctype html><html><body><h1>Office harness</h1><script>document.body.dataset.ready = "true"</script></body></html>\n');
writeFileSync(join(workspace, 'sample.svg'), '<svg xmlns="http://www.w3.org/2000/svg" width="160" height="90"><rect width="160" height="90" fill="#246"/><text x="12" y="48" fill="white">Office</text></svg>\n');
writeFileSync(join(workspace, 'sample.png'), Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=', 'base64'));
writeFileSync(join(workspace, 'sample.parquet'), Buffer.from([0x50, 0x41, 0x52, 0x31, 0, 0, 0, 0, 0x50, 0x41, 0x52, 0x31]));
writeFileSync(join(workspace, 'Sample.java'), 'public class Sample { public static int answer() { return 42; } }\n');
const compiled = spawnSync('javac', ['Sample.java'], { cwd: workspace, encoding: 'utf8' });
if (compiled.status !== 0) {
	// Pre-compiled Java 8 classfile for: public class Sample { public static int answer() { return 42; } }
	// Used when javac is unavailable on the host.
	const classHex =
		'cafebabe0000003400100a0003000c07000d07000e0100063c696e69743e010003282956' +
		'010004436f646501000f4c696e654e756d6265725461626c65010006616e737765720100' +
		'0328294901000a536f7572636546696c6501000b53616d706c652e6a6176610c00040005' +
		'01000653616d706c650100106a6176612f6c616e672f4f626a6563740021000200030000' +
		'00000002000100040005000100060000001d00010001000000052ab70001b10000000100' +
		'0700000006000100000001000900080009000100060000001c0001000000000004102aac' +
		'000000010007000000060001000000010001000a00000002000b';
	writeFileSync(join(workspace, 'Sample.class'), Buffer.from(classHex, 'hex'));
	log('[sandbox] javac unavailable; wrote prebuilt Sample.class');
}
mkdirSync(join(workspace, '.gemini', 'demo', 'brain'), { recursive: true });
writeFileSync(join(workspace, '.gemini', 'demo', 'brain', 'plan.md'), '# Antigravity artifact\n\nA real artifact document.\n');

/* A small stored-entry ZIP writer: enough for genuine DOCX/XLSX/PPTX/EPUB fixtures,
 * without adding a package dependency to the probe. */
const crcTable = Array.from({ length: 256 }, (_, n) => {
	let c = n;
	for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
	return c >>> 0;
});
const crc32 = (buffer) => {
	let c = 0xffffffff;
	for (const byte of buffer) c = crcTable[(c ^ byte) & 255] ^ (c >>> 8);
	return (c ^ 0xffffffff) >>> 0;
};
function zipStore(entries) {
	const locals = [];
	const centrals = [];
	let offset = 0;
	for (const [name, value] of Object.entries(entries)) {
		const path = Buffer.from(name);
		const data = Buffer.from(value);
		const crc = crc32(data);
		const local = Buffer.alloc(30);
		local.writeUInt32LE(0x04034b50, 0);
		local.writeUInt16LE(20, 4);
		local.writeUInt16LE(0x800, 6);
		local.writeUInt16LE(0, 8);
		local.writeUInt32LE(crc, 14);
		local.writeUInt32LE(data.length, 18);
		local.writeUInt32LE(data.length, 22);
		local.writeUInt16LE(path.length, 26);
		locals.push(local, path, data);
		const central = Buffer.alloc(46);
		central.writeUInt32LE(0x02014b50, 0);
		central.writeUInt16LE(20, 4);
		central.writeUInt16LE(20, 6);
		central.writeUInt16LE(0x800, 8);
		central.writeUInt32LE(crc, 16);
		central.writeUInt32LE(data.length, 20);
		central.writeUInt32LE(data.length, 24);
		central.writeUInt16LE(path.length, 28);
		central.writeUInt32LE(offset, 42);
		centrals.push(central, path);
		offset += local.length + path.length + data.length;
	}
	const centralSize = centrals.reduce((sum, part) => sum + part.length, 0);
	const end = Buffer.alloc(22);
	end.writeUInt32LE(0x06054b50, 0);
	end.writeUInt16LE(Object.keys(entries).length, 8);
	end.writeUInt16LE(Object.keys(entries).length, 10);
	end.writeUInt32LE(centralSize, 12);
	end.writeUInt32LE(offset, 16);
	return Buffer.concat([...locals, ...centrals, end]);
}
const xml = (body) => `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>${body}`;
writeFileSync(join(workspace, 'sample.xlsx'), zipStore({
	'[Content_Types].xml': xml('<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>'),
	'_rels/.rels': xml('<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>'),
	'xl/workbook.xml': xml('<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Harness" sheetId="1" r:id="rId1"/></sheets></workbook>'),
	'xl/_rels/workbook.xml.rels': xml('<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>'),
	'xl/worksheets/sheet1.xml': xml('<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Office harness</t></is></c><c r="B1"><v>42</v></c></row></sheetData></worksheet>')
}));
writeFileSync(join(workspace, 'sample.docx'), zipStore({
	'[Content_Types].xml': xml('<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>'),
	'_rels/.rels': xml('<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>'),
	'word/document.xml': xml('<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Office harness DOCX</w:t></w:r></w:p></w:body></w:document>')
}));
writeFileSync(join(workspace, 'sample.pptx'), zipStore({
	'[Content_Types].xml': xml('<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/><Override PartName="/ppt/slides/slide1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/><Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml"/><Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/><Override PartName="/ppt/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/></Types>'),
	'_rels/.rels': xml('<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/></Relationships>'),
	'ppt/presentation.xml': xml('<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId2"/></p:sldMasterIdLst><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>'),
	'ppt/_rels/presentation.xml.rels': xml('<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/></Relationships>'),
	'ppt/slideMasters/slideMaster1.xml': xml('<p:sldMaster xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:sldLayoutIdLst><p:sldLayoutId id="1" r:id="rId1"/></p:sldLayoutIdLst></p:sldMaster>'),
	'ppt/slideMasters/_rels/slideMaster1.xml.rels': xml('<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="../theme/theme1.xml"/></Relationships>'),
	'ppt/slideLayouts/slideLayout1.xml': xml('<p:sldLayout xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" type="blank"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld></p:sldLayout>'),
	'ppt/slideLayouts/_rels/slideLayout1.xml.rels': xml('<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="../slideMasters/slideMaster1.xml"/></Relationships>'),
	'ppt/theme/theme1.xml': xml('<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Harness"><a:themeElements><a:clrScheme name="Harness"><a:dk1><a:srgbClr val="000000"/></a:dk1><a:lt1><a:srgbClr val="FFFFFF"/></a:lt1></a:clrScheme></a:themeElements></a:theme>'),
	'ppt/slides/slide1.xml': xml('<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="9144000" cy="6858000"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Office harness PPTX</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>'),
	'ppt/slides/_rels/slide1.xml.rels': xml('<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/></Relationships>')
}));
writeFileSync(join(workspace, 'sample.epub'), zipStore({
	'mimetype': 'application/epub+zip',
	'META-INF/container.xml': xml('<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0"><rootfiles><rootfile full-path="OEBPS/content.xhtml" media-type="application/xhtml+xml"/></rootfiles></container>'),
	'OEBPS/content.xhtml': '<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Office harness</title></head><body><h1>EPUB page</h1></body></html>'
}));
writeFileSync(join(workspace, 'sample.zip'), zipStore({ 'readme.txt': 'Office harness archive\n' }));

const pdfContent = 'BT /F1 18 Tf 72 720 Td (Office harness PDF) Tj ET\n';
const pdfObjects = [
	'<< /Type /Catalog /Pages 2 0 R >>',
	'<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
	'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>',
	'<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>',
	`<< /Length ${Buffer.byteLength(pdfContent)} >>\nstream\n${pdfContent}endstream`
];
let pdf = '%PDF-1.4\n';
const offsets = [0];
pdfObjects.forEach((object, index) => { offsets.push(Buffer.byteLength(pdf)); pdf += `${index + 1} 0 obj\n${object}\nendobj\n`; });
const xref = Buffer.byteLength(pdf);
pdf += `xref\n0 ${pdfObjects.length + 1}\n0000000000 65535 f \n`;
for (const offset of offsets.slice(1)) pdf += `${String(offset).padStart(10, '0')} 00000 n \n`;
pdf += `trailer\n<< /Size ${pdfObjects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
writeFileSync(join(workspace, 'sample.pdf'), pdf);

const git = (gitArgs) => spawnSync('git', gitArgs, { cwd: workspace, stdio: 'ignore' });
git(['init', '-q']);
git(['config', 'user.name', 'GGS Harness']);
git(['config', 'user.email', 'ggs-harness@example.invalid']);
git(['add', 'sample.ts']);
git(['commit', '-qm', 'harness fixture']);

const direct = args.includes('--direct');
let devPort = direct ? 5173 : 5173 + (process.pid % 500);
while (!direct && spawnSync('lsof', ['-nP', `-iTCP:${devPort}`, '-sTCP:LISTEN'], { encoding: 'utf8' }).stdout.trim()) devPort++;
const harnessPage = `dev/dev-harness.html?full=1&quick=1&pages=1&run=${runId}&reportFile=${encodeURIComponent(reportFile)}&heartbeat=${encodeURIComponent(join(sandbox, 'heartbeat.txt'))}&workspace=${encodeURIComponent(workspace)}${only ? `&only=${encodeURIComponent(only)}` : ''}`;
const appEnv = {
	...process.env,
	HOME: home,
	USERPROFILE: home,
	RUSTUP_HOME: process.env.RUSTUP_HOME ?? join(homedir(), '.rustup'),
	CARGO_HOME: process.env.CARGO_HOME ?? join(homedir(), '.cargo'),
	CARGO_PROFILE_GGS_NODE_LTO: 'off',
	CARGO_PROFILE_GGS_NODE_CODEGEN_UNITS: '16',
	GGS_HOME: ggsHome,
	GGS_INSTANCE_ID: `extension-pages-${process.pid}`,
	GGS_DEV_HARNESS: harnessPage,
	GGS_DEV_HARNESS_DIAG: `${join(sandbox, 'diagnostic.json')}|`,
	GGS_VSCODE_SHIM: join(appDir, 'target', 'studio', 'vscode-shim.cjs'),
	GGS_BUNDLE_GIT_GRAPH: '0',
	GGS_BUNDLE_CLAUDE_CODE: '0'
};
// Prepare outside tauri's 180 s dev-server wait. The dev command below then only starts
// Vite, on this run's own port, so a parallel probe cannot trigger a startup timeout or
// a port collision.
if (!noPrepare) {
	log(`[prepare] node scripts/prepare.mjs (port ${devPort})`);
	const prepared = spawnSync('node', ['scripts/prepare.mjs'], { cwd: appDir, env: appEnv, encoding: 'utf8', timeout: 900000 });
	appendFileSync(tauriLog, prepared.stdout ?? '');
	appendFileSync(tauriLog, prepared.stderr ?? '');
	if (prepared.status !== 0) throw new Error(`prepare.mjs failed (${prepared.status ?? prepared.error}); see ${tauriLog}`);
}
let vite = null;
if (direct) {
	const listening = spawnSync('lsof', ['-nP', `-iTCP:${devPort}`, '-sTCP:LISTEN'], { encoding: 'utf8' }).stdout.trim();
	if (!listening) {
		vite = spawn('npx', ['vite', '--port', String(devPort), '--strictPort'], { cwd: appDir, detached: true, stdio: ['ignore', 'pipe', 'pipe'], env: appEnv });
		vite.stdout.on('data', (chunk) => appendFileSync(tauriLog, chunk));
		vite.stderr.on('data', (chunk) => appendFileSync(tauriLog, chunk));
	}
	let ready = false;
	for (let attempt = 0; attempt < 80 && !ready; attempt++) {
		try { ready = (await fetch(`http://localhost:${devPort}/dev/dev-harness.html`)).ok; } catch { /* not up yet */ }
		if (!ready) await sleep(250);
	}
	if (!ready) throw new Error(`the dev harness is not served on ${devPort}`);
}
const devConfig = JSON.stringify({ build: { devUrl: `http://localhost:${devPort}`, beforeDevCommand: `npm run dev:vite -- --port ${devPort} --strictPort` } });
const app = direct
	? spawn(join(appDir, 'target', 'studio', 'cargo', 'debug', 'git-graph-studio'), [workspace], { cwd: appDir, detached: true, stdio: ['ignore', 'pipe', 'pipe'], env: appEnv })
	: spawn('npx', ['tauri', 'dev', '--no-watch', '--config', devConfig, '--', '--', workspace], { cwd: appDir, detached: true, stdio: ['ignore', 'pipe', 'pipe'], env: appEnv });
app.stdout.on('data', (chunk) => appendFileSync(tauriLog, chunk));
app.stderr.on('data', (chunk) => appendFileSync(tauriLog, chunk));
const caffeinate = process.platform === 'darwin' ? spawn('caffeinate', ['-d', '-i'], { stdio: 'ignore' }) : null;
const stopApp = async () => {
	if (app.exitCode === null) {
		app.kill('SIGINT');
		await sleep(3000);
	}
	try { process.kill(-app.pid, 'SIGTERM'); } catch { /* already gone */ }
	if (vite) { try { process.kill(-vite.pid, 'SIGTERM'); } catch { /* already gone */ } }
	await sleep(1000);
	try { process.kill(-app.pid, 'SIGKILL'); } catch { /* already gone */ }
	if (vite) { try { process.kill(-vite.pid, 'SIGKILL'); } catch { /* already gone */ } }
	caffeinate?.kill();
};
process.on('exit', () => {
	if (app.exitCode === null) { try { process.kill(-app.pid, 'SIGTERM'); } catch { /* gone */ } }
	if (vite) { try { process.kill(-vite.pid, 'SIGTERM'); } catch { /* gone */ } }
});
process.on('SIGINT', () => process.exit(130));
process.on('SIGTERM', () => process.exit(143));

let report = null;
let rowCount = 0;
const deadline = Date.now() + timeoutSec * 1000;
while (Date.now() < deadline) {
	await sleep(2000);
	if (app.exitCode !== null) {
		log(`[fatal] tauri dev exited early (${app.exitCode}); see ${tauriLog}`);
		break;
	}
	if (!existsSync(reportFile)) continue;
	try {
		const current = JSON.parse(readFileSync(reportFile, 'utf8'));
		const rows = current.report ?? [];
		for (; rowCount < rows.length; rowCount++) {
			const row = rows[rowCount];
			log(`[${row.status}] ${row.group} — ${row.name}${row.detail ? ` — ${String(row.detail).slice(0, 180)}` : ''}`);
		}
		if (!current.partial) { report = current; break; }
	} catch { /* a report write is mid-replacement; read it next tick */ }
}
if (!report) report = existsSync(reportFile) ? JSON.parse(readFileSync(reportFile, 'utf8')) : { report: [], partial: true };
const publicReport = join(appDir, 'target', 'studio', 'extension-pages-report.json');
writeFileSync(publicReport, JSON.stringify(report, null, '\t'));
const failures = (report.report ?? []).filter((row) => row.status === 'fail').length;
const skips = (report.report ?? []).filter((row) => row.status === 'skip').length;
log(`[done] ${(report.report ?? []).length - failures - skips} passed, ${failures} failed, ${skips} skipped — ${reportFile}`);
if (!keep) await stopApp();
else log('[keep] the app stays open; Ctrl-C this probe to stop it');
process.exit(report.partial || failures ? 1 : 0);
