// Assembles everything the app build consumes under <project>/target/studio/, so no generated
// file ever lands in the source tree:
//
//   target/studio/public/   the Vite public dir: static/** (the theme files, the README
//                           renderer's vendored markdown-it, the chrome icon) — nothing of
//                           any plugin (each package builds its own contents, elsewhere)
//   target/studio/icons/    the app icons `tauri icon` derives from the app's own icon source
//   target/studio/cargo/    the Cargo target dir (src-tauri/.cargo/config.toml)
//   target/studio/dist/     the Vite build output (vite.config.ts)
//
//   node scripts/prepare.mjs --icons-only   the compile-time half alone: everything
//                                           tauri-build verifies on every compile of the
//                                           app — the seam check, the icons
//                                           `generate_context!()` embeds, the (placeholder)
//                                           sidecar copies, node-host.cjs / vscode-shim.cjs
//                                           and the (empty) bundled extensions directory —
//                                           and nothing of the installer build (no sidecar
//                                           compilation, no marketplace fetch, no daemon, no
//                                           packing; the placeholders are replaced by the
//                                           real binaries on the full pass; docs/
//                                           ci-speed-plan.md P2 and the 2026-11-18 CI pass)
//
// The bundled VSIX packages the installer carries are the marketplace's per-architecture
// builds (Open VSX — fetched by scripts/fetch-marketplace-extensions.mjs; no package has a
// local source, so a fetch that cannot be served from cache leaves the package unpacked —
// or fails the build in require mode). Which packages ride in the installer is a build-time
// choice (GGS_BUNDLE_GIT_GRAPH / GGS_BUNDLE_CLAUDE_CODE — CI's release form forwards its
// checkboxes): both ride in every build by default (2026-11-07, the owner's direction;
// GGS_BUNDLE_*=0 or an unchecked box leaves a package out). The first launch installs
// whatever was packed, like VS Code's bundled extensions.
import { checkSeams } from './check-seams.mjs';
import { fetchMarketplacePackages } from './fetch-marketplace-extensions.mjs';
import { buildNodeHost } from './node-host-bundle.mjs';
import { copyFileSync, cpSync, existsSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';

// The seam rules first: nothing under src/ or static/ may name the git-graph-rs extension's
// artifacts (it is a plugin; the app's only interface to it is the extension platform), so a
// violation fails the build before anything is assembled.
checkSeams();
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

const appDir = join(dirname(fileURLToPath(import.meta.url)), '..');
const out = join(appDir, 'target', 'studio');
// The Rust workspace's root — every cargo invocation below runs here.
const srcTauri = join(appDir, 'src-tauri');
const publicDir = join(out, 'public');
// The test-compile half (see the usage note): icons and nothing else.
const iconsOnly = process.argv.includes('--icons-only');

function requireArtifact(path, hint) {
	if (!existsSync(path)) {
		console.error(`${path} not found - ${hint}`);
		process.exit(1);
	}
	return path;
}

/* 1. The public dir: the app's static sources and the README renderer's markdown-it. */
if (!iconsOnly) {
	// Windows keeps handles on the public dir for a moment after a dev server or Explorer
	// touched it; retrying makes the build resilient to that instead of failing with EPERM.
	rmSync(publicDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
	mkdirSync(publicDir, { recursive: true });
	cpSync(join(appDir, 'static'), publicDir, { recursive: true });
}

// The app's own chrome icon (the title bar's logo, served at /icons/icon.png) doubles as
// the source every installer icon derives from below — an app asset since the extension
// left this tree, carried in static/ like every other public file.
const iconSource = requireArtifact(join(appDir, 'static', 'icons', 'icon.png'), 'static/icons/icon.png is missing from the source tree');

/* 2. The app icons, once. */
const appIcons = join(out, 'icons');
if (!existsSync(join(appIcons, 'icon.ico')) || !existsSync(join(appIcons, '32x32.png'))) {
	mkdirSync(appIcons, { recursive: true });
	const tauri = join(appDir, 'node_modules', '.bin', process.platform === 'win32' ? 'tauri.cmd' : 'tauri');
	const result = spawnSync(tauri, ['icon', iconSource, '-o', appIcons], {
		stdio: 'inherit',
		shell: process.platform === 'win32'
	});
	if (result.status !== 0) {
		console.error('Generating the app icons failed');
		process.exit(1);
	}
}

/* The sidecar copy Tauri bundles: externalBin wants `<name>-<target-triple>[.exe]`, which the
 * installer drops next to the main binary (that is where ext_process's host lookup finds it). */
const TRIPLES = {
	'win32-x64': 'x86_64-pc-windows-msvc',
	'win32-arm64': 'aarch64-pc-windows-msvc',
	'linux-x64': 'x86_64-unknown-linux-gnu',
	'linux-arm64': 'aarch64-unknown-linux-gnu',
	'darwin-x64': 'x86_64-apple-darwin',
	'darwin-arm64': 'aarch64-apple-darwin'
};
const exeSuffix = process.platform === 'win32' ? '.exe' : '';
function sidecarPath(name) {
	const triple = TRIPLES[`${process.platform}-${process.arch}`] ?? `${process.platform}-${process.arch}`;
	return join(out, 'bundled', 'binaries', `${name}-${triple}${exeSuffix}`);
}
function stageSidecar(built, name) {
	mkdirSync(join(out, 'bundled', 'binaries'), { recursive: true });
	copyFileSync(built, sidecarPath(name));
}

/* A sidecar package's own binary, built through cargo (target-dir resolved the way
 * cargo itself resolves it — a caller's CARGO_TARGET_DIR env overrides the config). */
function sidecarBinary(bin, profile) {
	const exe = `${bin}${exeSuffix}`;
	const meta = spawnSync('cargo', ['metadata', '--format-version', '1', '--no-deps'],
		{ cwd: srcTauri, encoding: 'utf8', shell: process.platform === 'win32' });
	let targetDir = join(out, 'cargo');
	try {
		const resolved = JSON.parse(meta.stdout ?? '').target_directory;
		if (typeof resolved === 'string' && resolved !== '') targetDir = resolved;
	} catch {
		// unparseable metadata — the configured guess above stands
	}
	const built = spawnSync('cargo', ['build', '--profile', profile, '-p', bin, '--bin', bin],
		{ cwd: srcTauri, stdio: 'inherit', shell: process.platform === 'win32' });
	const path = join(targetDir, profile, exe);
	if (built.status === 0 && existsSync(path)) return path;
	console.error(`Building ${bin} failed (${built.status ?? 'spawn failed'}; looked at ${path}) — refusing to pack without it`);
	process.exit(1);
}



/* 3. The sidecar binaries — both are their own packages now (the restructure's
 *    P2-8/P2-9): ggs-node (the pretend Node runtime, the default `node`-backend host,
 *    whose N-API host loads a package's `.node`) builds on its own ggs-node profile,
 *    ggs-bash (Windows-only) on release. A package's own `.node` addon arrives inside
 *    its VSIX — nothing of any plugin compiles here anymore.
 *
 * The compile-time half (--icons-only) stages EMPTY placeholder copies under the
 * externalBin names instead of building the real binaries (2026-11-18, the CI speed
 * pass): tauri-build's build script only copies these paths beside the target binary —
 * nothing compiles or runs their contents — and the full prepare pass below rebuilds
 * and re-stages the real binaries before `tauri build` compiles or packs anything.
 * The test suites never consume these copies either: every spawn resolves the sidecar
 * through GGS_ENGINE_HOST or the cargo-built binary beside the test binaries
 * (ggs-base sidecar::resolve_host), so a placeholder costs nothing but a touch. */
if (iconsOnly) {
	mkdirSync(join(out, 'bundled', 'binaries'), { recursive: true });
	for (const name of process.platform === 'win32'
		? ['ggs-node', 'ggs-bash', 'ggs-config']
		: ['ggs-node', 'ggs-config']) {
		const target = sidecarPath(name);
		if (!existsSync(target)) writeFileSync(target, '');
	}
} else {
	const nodeRuntimeBin = sidecarBinary('ggs-node', 'ggs-node');
	// ggs-config (module 19): the one-command Remote Access setup, shipped on every
	// platform (the restructure's P2-11) — release like ggs-bash.
	const ggsConfigBin = sidecarBinary('ggs-config', 'release');
	// GGS Bash (module 18, Windows-only since 2026-10-14) is its own package now (the
	// restructure's P2-8): built here and staged as an externalBin copy like ggs-node —
	// the app crate no longer compiles the shell at all.
	const ggsBashBin = process.platform === 'win32' ? sidecarBinary('ggs-bash', 'release') : null;

	/* The sidecar copies Tauri bundles (staged below). */
	stageSidecar(nodeRuntimeBin, 'ggs-node');
	if (ggsBashBin) stageSidecar(ggsBashBin, 'ggs-bash');
	stageSidecar(ggsConfigBin, 'ggs-config');
}

/* 3½. The real-Node extension host bundle (`node-host.cjs`): the entry a system Node runs
 * as one extension's host process when a runtime is available — the same `vscode` shim the
 *  sandboxed frames carry, over the ggs-ext/1 stdio channel, with `require('vscode')`
 * intercepted and every other require resolving through Node's own machinery (a package's
 * `.node` NAPI addon, its ESM, its workers, its `node_modules`). The one vite lib-mode
 * config lives in node-host-bundle.mjs (the dev-loop helper scripts/build-node-host.mjs
 * shares it). */
{
	await buildNodeHost(appDir, out);

	// The `vscode` shim for ggs-node's own hosting of frame programs: an IIFE the Boa
	// context evaluates, installing `__ggsVscodeShim` on its global. Only this second
	// bundle of the block builds inline — its vite handle is imported here, after
	// buildNodeHost() took the first bundle (and its own import) away.
	const { build } = await import('vite');
	await build({
		configFile: false,
		logLevel: 'warn',
		build: {
			outDir: join(out, 'bundled', 'app-resources'),
			emptyOutDir: false,
			minify: false,
			sourcemap: false,
			target: 'node20',
			lib: {
				entry: join(appDir, 'src', 'hosts', 'ggsVscodeShim.ts'),
				formats: ['iife'],
				name: '__ggsVscodeShim'
			},
			rollupOptions: {
				output: { entryFileNames: 'vscode-shim.cjs' }
			}
		}
	});
	copyFileSync(join(out, 'bundled', 'app-resources', 'vscode-shim.cjs'), join(out, 'vscode-shim.cjs'));
}

// The compile-time half stops here: everything below serves the installer build (the
// marketplace fetch, the bundled packages, the GGS Remote daemon), and a test compile
// embeds none of it. Everything ABOVE it is what tauri-build verifies on every compile
// of the app — the icons `generate_context!()` embeds, the sidecar copies the platform's
// externalBin names, and the bundle.resources map (node-host.cjs, vscode-shim.cjs, the
// bundled extensions directory) — so CI's test jobs and the installer build's timings
// pass stage exactly this (2026-10-15: a missing path fails the app's build script with
// `resource path ... doesn't exist`, clippy and cargo test included).
if (iconsOnly) {
	mkdirSync(join(out, 'bundled', 'app-resources', 'extensions'), { recursive: true });
	console.log(`Prepared ${out} (compile-time assets only)`);
	process.exit(0);
}

/* The marketplace packages the installer carries (Open VSX, per architecture — see
 * scripts/fetch-marketplace-extensions.mjs). Which packages are packed is the build's
 * choice (the GGS_BUNDLE_* env, the release form's checkboxes in CI); `--vsix`/
 * GGS_BUNDLED_VSIX still outranks the registry for git-graph-rs — a developer
 * substituting a specific build means it. There is no local source anymore (the
 * extension lives in its own repository, outside this tree): a selected package that the
 * fetch cannot serve fails the build in require mode (CI, build-studio.bat) and is
 * simply not packed otherwise. */
const externalVsix = (() => {
	const flag = process.argv.indexOf('--vsix');
	return flag >= 0 ? process.argv[flag + 1] : process.env.GGS_BUNDLED_VSIX;
})();
// A build pass (--build, tauri.conf.json's beforeBuildCommand) re-checks the registry
// even when the cache is fresh (2026-09-30, the owner's direction: an installer must
// carry open-vsx.org's latest extension builds). The re-check is a lookup, not a
// re-download — a same-version answer reuses the cached file; a dev iteration keeps
// the TTL and never phones home.
const buildPass = process.argv.includes('--build');
const marketplace = await fetchMarketplacePackages({
	cacheDir: join(out, 'marketplace-cache'),
	ttlHours: buildPass ? 0 : undefined
});
const gitGraphMarketplace = marketplace['git-graph-rs'];
// Nothing of an unselected package ships.
const packGitGraph = Boolean(externalVsix) || gitGraphMarketplace?.selected !== false;

/* 4. The bundled packages — the app ships extensions as packages beside the app, not
 *    as embedded built-ins: tauri.conf.json's bundle.resources packs this whole directory
 *    (a directory mapping, so the file set is the build's to decide — an unpacked
 *    selection leaves no file behind) and the app's first-launch pass installs exactly
 *    what sits at its top level (cmd_ext::install_missing_bundled — it names no id).
 *
 *      extensions/git-graph-rs.vsix   the marketplace's build (or the --vsix
 *                                     substitution, verbatim)
 *      extensions/claude-code.vsix    the marketplace's build (packed by default; a
 *                                     build that leaves it out ships none)
 *
 *    The directory is rebuilt from nothing every run (a stale file here would ship: the
 *    mapping packs whatever sits in it). `--vsix <path>` (or GGS_BUNDLED_VSIX) substitutes
 *    a ready-built package for git-graph-rs: the named VSIX is bundled as-is — its
 *    engine, its manifest, its code. */
const bundledDir = join(out, 'bundled', 'app-resources', 'extensions');
rmSync(bundledDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
mkdirSync(bundledDir, { recursive: true });
if (externalVsix) {
	copyFileSync(requireArtifact(externalVsix, 'the --vsix path names a file that does not exist'), join(bundledDir, 'git-graph-rs.vsix'));
} else if (!packGitGraph) {
	console.log('git-graph-rs: not selected for this build — not packed (the Extensions view installs it from the marketplace)');
} else if (gitGraphMarketplace?.path) {
	copyFileSync(gitGraphMarketplace.path, join(bundledDir, 'git-graph-rs.vsix'));
	console.log(`Packed git-graph-rs ${gitGraphMarketplace.version} @${gitGraphMarketplace.targetPlatform} from the marketplace`);
} else {
	console.warn('git-graph-rs: marketplace fetch unavailable — not packed (the Extensions view installs it from the marketplace)');
}

/* claude-code rides by the same build-time choice, and its default is in
 * (2026-11-07, the owner's direction: every installer carries it); only
 * GGS_BUNDLE_CLAUDE_CODE=0 — or CI's release form unchecking its box — leaves
 * it out (the Extensions view's marketplace row then installs it on demand). */
const claudeCode = marketplace['claude-code'];
if (claudeCode?.path) {
	copyFileSync(claudeCode.path, join(bundledDir, 'claude-code.vsix'));
	console.log(`Packed claude-code ${claudeCode.version} @${claudeCode.targetPlatform} from the marketplace`);
} else if (claudeCode?.selected === false) {
	console.log('claude-code: not selected for this build — not packed (the Extensions view installs it from the marketplace)');
} else {
	console.warn('claude-code: the marketplace fetch failed — not packed (a required build would have failed already)');
}

/* GGS Remote (docs/ggs-remote-plan.md §15.3) is the one bundled package with a local source:
 * its packer builds the tray daemon for this platform (cargo, release) and writes the VSIX
 * straight into the bundled directory. On by default for a build pass, opt-in for a dev
 * start (GGS_BUNDLE_GGS_REMOTE=1) so `tauri dev` stays quick; GGS_BUNDLE_GGS_REMOTE=0 opts a
 * build out. */
const bundleRemote = process.env.GGS_BUNDLE_GGS_REMOTE ?? (buildPass ? '1' : '0');
if (bundleRemote === '1') {
	const packer = join(appDir, 'extensions-src', 'ggs-remote', 'build.mjs');
	const packed = spawnSync(process.execPath, [packer, '--out', join(bundledDir, 'ggs-remote.vsix')], { stdio: 'inherit' });
	if (packed.status !== 0) throw new Error('packing GGS Remote failed');
} else {
	console.log('ggs-remote: not packed (GGS_BUNDLE_GGS_REMOTE=1 packs it into a dev run)');
}

/* Sandbox (GPL-3.0-only, hanafubuki-agent-sandbox): packed as an independent VSIX
 * (`sandbox.vsix`) so it appears in the Extensions list and can be installed/uninstalled
 * cleanly without infecting the MIT-licensed GGS core. */
const bundleSandbox = process.env.GGS_BUNDLE_SANDBOX ?? (buildPass ? '1' : '0');
if (bundleSandbox === '1') {
	const packer = join(appDir, 'extensions-src', 'ggs-sandbox', 'build.mjs');
	const packed = spawnSync(process.execPath, [packer, '--out', join(bundledDir, 'sandbox.vsix')], { stdio: 'inherit' });
	if (packed.status !== 0) throw new Error('packing Sandbox extension failed');
} else {
	console.log('sandbox: not packed (GGS_BUNDLE_SANDBOX=1 packs it into a dev run)');
}

/* The remote workbench build (vite.remote.config.ts → dist/remote/) is what an instance
 * serves to the GGS Remote daemon. A build pass makes it after the main build
 * (`npm run build:vite`); a dev start makes it once when it is missing, since the debug
 * app reads it from disk (`npm run dev:remote` keeps it current while editing). */
if (!buildPass && process.env.GGS_REMOTE_BUILD !== '0' && !existsSync(join(out, 'dist', 'remote', 'remote.html'))) {
	const vite = spawnSync('npx vite build -c vite.remote.config.ts', { cwd: appDir, shell: true, stdio: 'inherit' });
	if (vite.status !== 0) console.warn('the remote workbench build failed — remote sessions of this dev run will not load');
}

console.log(`Prepared ${out}`);
