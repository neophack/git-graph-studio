// The remote shell's small DOM widgets: the codicon glyph every remote surface stamps
// with aria-hidden (built on platform/ui's icon, which carries the class shape), and the
// on/off switch the drawer's and the settings page's rows share (drawn by the shared
// .ggs-switch rules) — one definition instead of one per file.

import { icon } from '../platform/ui';

/** A codicon glyph, hidden from assistive technology (the label beside it names the row). */
export function codicon(name: string): HTMLElement {
	const span = icon(name);
	span.setAttribute('aria-hidden', 'true');
	return span;
}

/** The on/off switch a settings row carries (drawn by the shared .ggs-switch rules). */
export function toggleSwitch(on: boolean): HTMLElement {
	const track = document.createElement('span');
	track.className = 'switch ggs-switch' + (on ? ' on' : '');
	track.setAttribute('role', 'switch');
	track.setAttribute('aria-checked', on ? 'true' : 'false');
	track.appendChild(document.createElement('i'));
	return track;
}

/** Write plain text to the clipboard with a legacy textarea fallback for HTTP LAN sessions
 *  and older browsers where `navigator.clipboard.writeText` is unavailable or rejected. */
export async function copyTextWithFallback(text: string): Promise<boolean> {
	try {
		if (navigator.clipboard?.writeText) {
			await navigator.clipboard.writeText(text);
			return true;
		}
	} catch {
		/* fall through to execCommand */
	}
	try {
		const field = document.createElement('textarea');
		field.value = text;
		field.setAttribute('readonly', '');
		field.style.position = 'fixed';
		field.style.top = '-9999px';
		field.style.left = '-9999px';
		field.style.opacity = '0';
		document.body.appendChild(field);
		field.select();
		field.setSelectionRange(0, field.value.length);
		const done = document.execCommand('copy');
		field.remove();
		return done;
	} catch {
		return false;
	}
}
