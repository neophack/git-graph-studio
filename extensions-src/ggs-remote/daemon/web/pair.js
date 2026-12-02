// The loopback Settings page (docs/ggs-remote-plan.md §7.6, §7.9, R19): unified entry
// for access password, Google Authenticator 2FA QR code, Sandbox & Remote Path Scope
// settings, pairing links, Relay server, LAN listener, and CA certificate.
import { t, translate, el, postJson } from './i18n.js';

translate();
const ticket = new URLSearchParams(location.search).get('t') ?? '';
let unlock = '';
let relockTimer;

const show = (id, visible) => {
	document.getElementById(id).hidden = !visible;
};

async function putJson(url, body) {
	const response = await fetch(url, {
		method: 'PUT',
		headers: { 'content-type': 'application/json' },
		credentials: 'same-origin',
		body: JSON.stringify(body ?? {})
	});
	let data = null;
	try {
		data = await response.json();
	} catch {
		data = null;
	}
	return { ok: response.ok, status: response.status, data };
}

async function state() {
	const response = await fetch(`pair/state?t=${encodeURIComponent(ticket)}&u=${encodeURIComponent(unlock)}`);
	if (!response.ok) {
		document.querySelector('main').replaceChildren(el('section', { class: 'card' }, el('p', {}, t('reason.expired'))));
		return null;
	}
	return response.json();
}

function relativeTime(secs) {
	if (!secs) return t('never');
	const ago = Math.max(0, Date.now() / 1000 - secs);
	if (ago < 90) return `${Math.round(ago)} s`;
	if (ago < 5400) return `${Math.round(ago / 60)} min`;
	return `${Math.round(ago / 3600)} h`;
}

function renderTotp(status) {
	const visible = Boolean(status.unlocked && status.totpUri && status.totpSecret);
	show('totp-card', visible);
	if (!visible) return;
	const qr = document.getElementById('totp-qr');
	qr.replaceChildren(
		el(
			'div',
			{ class: 'link' },
			el('img', {
				alt: 'Google Authenticator 2FA QR',
				src: `pair/qr?t=${encodeURIComponent(ticket)}&u=${encodeURIComponent(unlock)}&text=${encodeURIComponent(status.totpUri)}`
			})
		)
	);
	document.getElementById('totp-secret').textContent = status.totpSecret;
}

function renderSandbox(status, visible) {
	show('sandbox-card', visible);
	if (!visible || !status.sandbox) return;
	const sb = status.sandbox;
	document.getElementById('sb-enabled').checked = sb.enabled !== false;
	document.getElementById('sb-global').checked = Boolean(sb.globalSandbox);
	document.getElementById('sb-net').value = sb.networkMode || (sb.networkAccess === false ? 'none' : 'all');
	document.getElementById('sb-mode').value = sb.localMode || 'plugin';
	document.getElementById('sb-remote-scope').value = sb.remotePathScope || 'sandbox-only';
}

async function render() {
	const status = await state();
	if (!status) return;
	show('first-form', !status.passwordSet);
	show('unlock-form', status.passwordSet && !status.unlocked);
	show('unlocked', status.unlocked);
	show('change', status.unlocked);
	show('ca', status.unlocked && status.tls?.mode === 'self-signed');
	renderTotp(status);
	renderSandbox(status, !status.passwordSet || status.unlocked);
	renderRelay(status, !status.passwordSet || status.unlocked);
	renderLan(status, !status.passwordSet || status.unlocked);
	if (!status.unlocked) return;
	document.getElementById('links-intro').textContent =
		status.hub?.state === 'online' ? t('linksRelay') : t('links');
	const links = document.getElementById('links');
	links.replaceChildren(
		...(status.links ?? []).map((link) =>
			el(
				'div',
				{ class: 'link' },
				el('img', {
					alt: link,
					src: `pair/qr?t=${encodeURIComponent(ticket)}&u=${encodeURIComponent(unlock)}&text=${encodeURIComponent(link)}`
				}),
				el('code', {}, link)
			)
		)
	);
	const foreign = document.getElementById('foreign');
	foreign.textContent = status.lastForeignAccess ? t('lastForeign', { t: relativeTime(status.lastForeignAccess) }) : t('firewall');
	document.getElementById('fingerprint').textContent = status.tls?.caFingerprint ?? '';
	const first = status.lanLinks?.[0] ?? status.links?.[0];
	if (first) {
		document.getElementById('ca-ios').href = new URL('ca.mobileconfig', first).href;
		document.getElementById('ca-crt').href = new URL('ca.crt', first).href;
	}
	clearTimeout(relockTimer);
	relockTimer = setTimeout(() => {
		unlock = '';
		render();
		document.getElementById('unlock-error').textContent = t('relocked');
	}, 5 * 60 * 1000);
}

document.getElementById('sandbox-form').addEventListener('submit', async (event) => {
	event.preventDefault();
	const error = document.getElementById('sb-error');
	const response = await putJson('pair/sandbox', {
		ticket,
		unlock,
		patch: {
			enabled: document.getElementById('sb-enabled').checked,
			globalSandbox: document.getElementById('sb-global').checked,
			networkMode: document.getElementById('sb-net').value,
			localMode: document.getElementById('sb-mode').value,
			remotePathScope: document.getElementById('sb-remote-scope').value
		}
	});
	if (response.ok) {
		error.textContent = t('saved');
		render();
	} else {
		const message = String(response.data?.error ?? response.status);
		alert(message);
		error.textContent = message;
	}
});

document.getElementById('totp-reset').addEventListener('click', async () => {
	const error = document.getElementById('totp-error');
	const response = await postJson('pair/totp/reset', { ticket, unlock });
	if (response.ok) {
		if (response.data?.unlock) unlock = response.data.unlock;
		error.textContent = t('saved');
		render();
	} else {
		error.textContent = String(response.data?.error ?? response.status);
	}
});

function renderLan(status, visible) {
	show('lan', visible);
	if (!visible) return;
	const port = document.getElementById('lan-port');
	const scheme = document.getElementById('lan-scheme');
	const configured = status.config ?? {};
	if (document.activeElement !== port) port.value = String(configured.port ?? status.port ?? '');
	if (document.activeElement !== scheme) scheme.value = configured.tls?.mode === 'none' ? 'http' : 'https';
	const line = status.listenError
		? t('lan.error', { msg: status.listenError })
		: status.listening
			? t('lan.listening', { port: status.port })
			: t('lan.binding', { port: status.port });
	const state = document.getElementById('lan-state');
	state.textContent = line;
	state.className = status.listenError ? 'error' : 'muted';
}

document.getElementById('lan-form').addEventListener('submit', async (event) => {
	event.preventDefault();
	const error = document.getElementById('lan-error');
	const port = Number(document.getElementById('lan-port').value);
	if (!Number.isInteger(port) || port < 1 || port > 65535) {
		error.textContent = t('lan.badPort');
		return;
	}
	const response = await postJson('pair/listener', {
		ticket,
		unlock,
		port,
		scheme: document.getElementById('lan-scheme').value
	});
	if (response.ok) {
		error.textContent = t('saved');
		render();
		if (response.data?.rebind) setTimeout(render, 2500);
	} else {
		const message = String(response.data?.error ?? response.status);
		alert(message);
		error.textContent = message;
	}
});

function relayState(hub) {
	switch (hub.state) {
		case 'no-password':
			return t('relay.noPassword');
		case 'connecting':
			return t('relay.connecting', { url: hub.url ?? '' });
		case 'online':
			return t('relay.online', { base: hub.publicBase ?? '' });
		case 'rejected':
			return t('relay.rejected', { reason: hub.reason ?? '' });
		case 'replaced':
			return t('relay.replaced');
		default:
			return t('relay.unconfigured');
	}
}

function renderRelay(status, visible) {
	show('relay', visible);
	if (!visible) return;
	const hub = status.hub ?? {};
	const settings = hub.settings ?? {};
	const url = document.getElementById('relay-url');
	const key = document.getElementById('relay-key');
	if (document.activeElement !== url) url.value = settings.url ?? '';
	if (document.activeElement !== key) key.value = settings.joinKey ?? '';
	document.getElementById('relay-state').textContent = relayState(hub);
	document.getElementById('relay-disconnect').hidden = hub.state === 'unconfigured';
}

document.getElementById('relay-form').addEventListener('submit', async (event) => {
	event.preventDefault();
	const error = document.getElementById('relay-error');
	const response = await postJson('pair/hub/connect', {
		ticket,
		unlock,
		url: document.getElementById('relay-url').value.trim(),
		joinKey: document.getElementById('relay-key').value
	});
	if (response.ok) {
		error.textContent = '';
		render();
	} else {
		const message = String(response.data?.error ?? response.status);
		alert(message);
		error.textContent = message;
	}
});

document.getElementById('relay-disconnect').addEventListener('click', async () => {
	await postJson('pair/hub/disconnect', { ticket, unlock });
	render();
});

document.getElementById('unlock-form').addEventListener('submit', async (event) => {
	event.preventDefault();
	const error = document.getElementById('unlock-error');
	const response = await postJson('pair/unlock', { ticket, password: document.getElementById('unlock-password').value });
	if (response.ok) {
		unlock = response.data.unlock;
		error.textContent = '';
		render();
	} else if (response.status === 429) {
		error.textContent = t('locked', { n: response.data?.retryAfter ?? 60 });
	} else {
		alert(t('wrongPassword'));
		error.textContent = t('wrongPassword');
	}
});

async function setPassword(input, errorId) {
	const error = document.getElementById(errorId);
	const response = await postJson('pair/password', { ticket, unlock, password: document.getElementById(input).value });
	if (response.ok) {
		unlock = response.data.unlock;
		error.textContent = t('saved');
		await render();
		// Scroll directly to the newly generated Google Authenticator QR code so the user
		// adds it to their phone right away.
		document.getElementById('totp-card')?.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
	} else {
		const message = response.data?.error === 'weak-password' ? t('weak') : String(response.data?.error ?? response.status);
		alert(message);
		error.textContent = message;
	}
}

document.getElementById('first-form').addEventListener('submit', (event) => {
	event.preventDefault();
	setPassword('first-password', 'first-error');
});
document.getElementById('change-form').addEventListener('submit', (event) => {
	event.preventDefault();
	setPassword('change-password', 'change-error');
});

render();
