// Markdown rendering for the workbench (the Markdown preview, the extension detail page's
// README): markdown-it - the same bundle the Git Graph webview ships, exposed as the
// workbench's own vendor asset by scripts/prepare.mjs - loaded once on first use, its output
// sanitised (no scripts, styles, frames or handler attributes; external links open in the
// browser, in-page anchors scroll, relative file links go to the caller's opener), and
// relative images resolved by the caller.

import { openUrl } from '@tauri-apps/plugin-opener';

/** A token as the renderer's rules see it: block tokens carry the source lines they cover
 *  (`map`, 0-based, [first, last)), and can gain attributes rendered on their opening tag. */
interface MarkdownItToken {
	map?: [number, number] | null;
	attrSet?(name: string, value: string): void;
}
type RenderRule = (tokens: MarkdownItToken[], idx: number, options: unknown, env: unknown, self: unknown) => string;

type MarkdownIt = {
	render(text: string): string;
	renderer: { rules: Record<string, RenderRule> };
};

/** How long the vendor script gets to load before a preview falls back to the source. */
const MARKDOWN_IT_LOAD_TIMEOUT_MS = 10_000;

let markdownItPromise: Promise<MarkdownIt | null> | null = null;

export function loadMarkdownIt(): Promise<MarkdownIt | null> {
	if (!markdownItPromise) {
		markdownItPromise = new Promise((resolve) => {
			// The bundled build exposes its constructed instance as `window.markdownit`
			// (all lowercase); `markdownIt` is accepted for any bundle that spells it so.
			const globals = window as unknown as { markdownit?: MarkdownIt; markdownIt?: MarkdownIt };
			const existing = globals.markdownit ?? globals.markdownIt;
			if (existing) return resolve(annotateSourceLines(existing));
			const script = document.createElement('script');
			script.src = import.meta.env.BASE_URL + 'vendor/markdown-it.min.js';
			// A script that never reports (a blocked load, a stalled webview) must not hang
			// every preview forever: after the grace period the source shows instead.
			const deadline = window.setTimeout(() => resolve(null), MARKDOWN_IT_LOAD_TIMEOUT_MS);
			script.onload = () => {
				window.clearTimeout(deadline);
				const loaded = globals.markdownit ?? globals.markdownIt;
				resolve(loaded ? annotateSourceLines(loaded) : null);
			};
			script.onerror = () => {
				window.clearTimeout(deadline);
				resolve(null);
			};
			document.head.appendChild(script);
		});
	}
	return markdownItPromise;
}

/** Wrap every renderer rule so a block token that knows its source lines carries them into
 *  the DOM as `data-line` - what the Markdown preview's scroll sync maps scrolling by. */
function annotateSourceLines(renderer: MarkdownIt): MarkdownIt {
	const rules = renderer?.renderer?.rules;
	if (!rules) return renderer;
	for (const [name, rule] of Object.entries(rules)) {
		if (typeof rule !== 'function') continue;
		rules[name] = (tokens, idx, options, env, self) => {
			const token = tokens[idx];
			if (token?.map && token.attrSet) token.attrSet('data-line', String(token.map[0]));
			return rule(tokens, idx, options, env, self);
		};
	}
	return renderer;
}

/** Strip the markup rendered markdown must never run inside the workbench: scripts, styles,
 *  event handler attributes and iframes. markdown-it escapes source text, but raw HTML passes
 *  through. Links: http(s) open in the system browser, in-page anchors scroll to their
 *  heading (the slugs are assigned here - markdown-it generates none), a relative file link
 *  opens through `links.openRelative` when the caller can serve one (the workbench preview)
 *  and is inert otherwise, and a scheme'd non-http link (mailto:) is inert either way. */
export function sanitizeMarkdown(article: ParentNode, links: { openRelative?: (href: string) => void } = {}): void {
	// A <link>, <base> or <meta http-equiv="refresh"> pasted through raw HTML would load a
	// stylesheet, retarget every relative link of the page, or navigate the webview to an
	// arbitrary URL - none has a place in a rendered document.
	for (const element of Array.from(article.querySelectorAll('script, style, link, base, meta, iframe, object, embed'))) {
		element.remove();
	}
	for (const element of article.querySelectorAll('*')) {
		for (const attribute of Array.from(element.attributes)) {
			const attrName = attribute.name.toLowerCase();
			if (attrName.startsWith('on') || attrName === 'srcdoc') {
				element.removeAttribute(attribute.name);
			} else if (attrName === 'href' || attrName === 'xlink:href' || attrName === 'action' || attrName === 'formaction') {
				if (/^\s*(javascript|vbscript|data):/i.test(attribute.value)) {
					element.removeAttribute(attribute.name);
				}
			}
		}
	}
	assignHeadingIds(article);
	for (const anchor of Array.from(article.querySelectorAll('a'))) {
		const href = anchor.getAttribute('href') ?? '';
		if (/^https?:/i.test(href)) {
			anchor.target = '_blank';
			anchor.rel = 'noopener';
			anchor.addEventListener('click', (event) => {
				event.preventDefault();
				void openUrl(href);
			});
		} else if (href.startsWith('#')) {
			// In-page anchor: scroll the article to its heading ourselves. The default
			// action is unusable here: an anchor that carries a target attribute opens a
			// new window - which the webview forwards to the system browser - and a
			// plain one jumps the whole page's URL hash instead of the article's pane.
			anchor.addEventListener('click', (event) => {
				event.preventDefault();
				let id = href.slice(1);
				try {
					id = decodeURIComponent(id);
				} catch {
					// A malformed %-escape keeps the raw form.
				}
				for (const candidate of article.querySelectorAll('[id]')) {
					if (candidate.id === id) {
						candidate.scrollIntoView({ block: 'start' });
						break;
					}
				}
			});
		} else if (/^[a-z][a-z0-9+.-]*:/i.test(href) || !links.openRelative) {
			// A scheme'd link nothing here opens (mailto:) or a relative one without an
			// opener (the extension README page): inert, its target shown as the tooltip.
			anchor.title = href;
			anchor.addEventListener('click', (event) => event.preventDefault());
		} else {
			anchor.addEventListener('click', (event) => {
				event.preventDefault();
				links.openRelative!(href);
			});
		}
	}
}

/** Give every heading without an id its GitHub-style slug, so a document's own `#anchor`
 *  links have a target: markdown-it generates none and the vendored bundle carries no
 *  anchor plugin. Duplicate slugs number `-1`, `-2`, the way GitHub spells them; ids raw
 *  HTML brought along are kept and counted. */
function assignHeadingIds(article: ParentNode): void {
	const used = new Set<string>();
	for (const element of Array.from(article.querySelectorAll('[id]'))) used.add(element.id);
	for (const heading of Array.from(article.querySelectorAll('h1, h2, h3, h4, h5, h6'))) {
		if (heading.id) continue;
		const slug = heading.textContent!.trim().toLowerCase()
			.replace(/[^\p{L}\p{N}\p{M}\s-]/gu, '')
			.replace(/\s+/g, '-');
		if (!slug) continue;
		let id = slug;
		for (let n = 1; used.has(id); n++) id = `${slug}-${n}`;
		heading.id = id;
		used.add(id);
	}
}

/** Render markdown into `article` (cleared first), sanitised, then resolve relative images
 *  through `resolveImage` (a data URL, or null to hide the image) and relative file links
 *  through `links.openRelative`. Returns false when the renderer is unavailable, so the
 *  caller can show the source instead. */
export async function renderMarkdown(text: string, article: HTMLElement, resolveImage?: (relative: string) => Promise<string | null>, links: { openRelative?: (href: string) => void } = {}): Promise<boolean> {
	const renderer = await loadMarkdownIt();
	if (!renderer) return false;
	const template = document.createElement('template');
	template.innerHTML = renderer.render(text);
	sanitizeMarkdown(template.content, links);
	article.replaceChildren(template.content);
	if (resolveImage) {
		for (const image of Array.from(article.querySelectorAll('img'))) {
			const src = image.getAttribute('src') ?? '';
			if (/^(https?:|data:)/i.test(src)) continue; // remote images load as-is
			const relative = src.replace(/^\.\//, '').replace(/^\//, '').split(/[?#]/)[0]!;
			void resolveImage(relative).then((url) => {
				if (url) image.src = url;
				else image.hidden = true;
			});
		}
	}
	return true;
}

/** The MIME type an image file's data URL needs, by extension. */
export function imageMime(name: string): string | null {
	const ext = name.slice(name.lastIndexOf('.') + 1).toLowerCase();
	switch (ext) {
		case 'png': return 'image/png';
		case 'jpg': case 'jpeg': return 'image/jpeg';
		case 'gif': return 'image/gif';
		case 'webp': return 'image/webp';
		case 'bmp': return 'image/bmp';
		case 'ico': return 'image/x-icon';
		case 'svg': return 'image/svg+xml';
		case 'avif': return 'image/avif';
		default: return null;
	}
}

/** The MIME type a video/audio file plays as, by extension — the media viewer's routing
 *  (a match opens the player instead of the hex dump the binary probe would reach). */
export function mediaMime(name: string): string | null {
	const ext = name.slice(name.lastIndexOf('.') + 1).toLowerCase();
	switch (ext) {
		case 'mp4': case 'm4v': return 'video/mp4';
		case 'mov': return 'video/quicktime';
		case 'webm': return 'video/webm';
		case 'mkv': return 'video/x-matroska';
		case 'avi': return 'video/x-msvideo';
		case 'wmv': return 'video/x-ms-wmv';
		case 'mpg': case 'mpeg': return 'video/mpeg';
		case '3gp': return 'video/3gpp';
		case 'mp3': return 'audio/mpeg';
		case 'm4a': return 'audio/mp4';
		case 'wav': return 'audio/wav';
		case 'ogg': case 'oga': case 'opus': return 'audio/ogg';
		case 'flac': return 'audio/flac';
		case 'aac': return 'audio/aac';
		case 'wma': return 'audio/x-ms-wma';
		case 'weba': return 'audio/webm';
		default: return null;
	}
}
