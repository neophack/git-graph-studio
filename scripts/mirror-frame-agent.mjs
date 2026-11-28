// The in-frame mirror agent (src/remote/mirror/frameAgent.ts) as ONE classic script, for the
// virtual module `virtual:mirror-frame-agent`: a webview staged on the backend's loopback
// origin is cross-origin to the workbench page, so the DOM replica's recorder and input
// replayer have to run inside that document — code the page loads from nowhere, inlined
// beside the composed boot (webviews.ts). Bundled here, with esbuild, because the agent is
// the mirror's own TypeScript (recorder.ts, replay.ts, protocol.ts): a second copy kept in
// step by hand would be the bug this module exists to avoid.
//
// The module's default export is the script's text. The text is inlined into an HTML
// `<script>`, so the two spellings that would end or escape that element are neutralized
// first. Under a dev server the agent's sources are watched: a change invalidates the
// module and the page takes the new agent on its next load.

import { build } from 'esbuild';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
export const MIRROR_FRAME_AGENT = 'virtual:mirror-frame-agent';
const AGENT_SOURCES = ['frameAgent.ts', 'recorder.ts', 'replay.ts', 'protocol.ts'].map((name) => resolve(root, 'src/remote/mirror', name));

let cached = null;

async function bundle() {
	if (cached !== null) return cached;
	const result = await build({
		entryPoints: [AGENT_SOURCES[0]],
		bundle: true,
		write: false,
		format: 'iife',
		platform: 'browser',
		target: ['es2020'],
		minify: true,
		legalComments: 'none',
		logLevel: 'silent'
	});
	const text = result.outputFiles[0].text;
	// `</script` ends the element from inside a string; `<!--` opens HTML's escaped-script
	// state; a raw control character (the protocol's token markers are U+0001) is legal but
	// has no business travelling through an HTML document. Each spelling below means the
	// same bytes to JavaScript.
	cached = text
		.replace(/<\/script/gi, '<\\/script')
		.replace(/<!--/g, '<\\u0021--')
		.replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f]/g, (char) => `\\u${char.charCodeAt(0).toString(16).padStart(4, '0')}`);
	return cached;
}

/** The Vite plugin: resolves and loads `virtual:mirror-frame-agent`. In a dev server it also
 *  watches the agent's own sources (they sit outside the module graph — esbuild bundled
 *  them) so an edit reaches the next page load without a restart. */
export function mirrorFrameAgentPlugin() {
	return {
		name: 'ggs-mirror-frame-agent',
		enforce: 'pre',
		resolveId(id) {
			return id === MIRROR_FRAME_AGENT ? `\0${MIRROR_FRAME_AGENT}` : null;
		},
		async load(id) {
			if (id !== `\0${MIRROR_FRAME_AGENT}`) return null;
			return `export default ${JSON.stringify(await bundle())};`;
		},
		configureServer(server) {
			server.watcher.add(AGENT_SOURCES);
			server.watcher.on('change', (file) => {
				if (!AGENT_SOURCES.includes(file)) return;
				cached = null;
				const module = server.moduleGraph.getModuleById(`\0${MIRROR_FRAME_AGENT}`);
				if (module) server.moduleGraph.invalidateModule(module);
			});
		}
	};
}
