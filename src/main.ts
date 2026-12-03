// The boot entry. It stays tiny on purpose: the workbench pulls in CodeMirror, xterm and the
// graph host, and that module graph is a large chunk to download and parse - so it is loaded
// asynchronously after the styles and the boot splash have painted, and the splash is dropped
// once the workbench's first frame is up. The window is never a blank dark rectangle.

import '@vscode/codicons/dist/codicon.css';
import './workbench/shell.css';
import './platform/ui/inspector.css';
import { bootReady, bootStage, webviewBeat } from './platform/ipc/app';
import { installGlobalContextMenu } from './platform/ui/globalContextMenu';
import { installVSCodeSelectDropdown } from './platform/ui/selectDropdown';
import { initSettings, loadSettingsFile } from './platform/settings';
import { installDesktopRemoteHooks } from './remote/desktopHooks';
import { installDeviceShell, primeDeviceShell } from './remote/deviceShell';
import { tauriBridgePresent } from './remote/assetUrl';

// The webview's own right-click menu is the host browser's chrome (back/refresh/save
// as/print/inspect) - never something this desktop app wants surfaced. Views that offer
// their own context menu already call preventDefault() on their own 'contextmenu' handler
// and keep it; everywhere else the fallback menu answers — Copy over whatever is selected
// (notifications, dialogs, tooltips, the Output view, previews), Paste into a focused
// field, Select All — so selectable text is copyable on every page, popups included.
// Devtools stay reachable from the Help menu.
installGlobalContextMenu(document);
// Replace native OS <select> popups (macOS Cocoa vibrancy menus) with VS Code's flat
// SelectBox dropdown list across every workbench view and dialog.
installVSCodeSelectDropdown(document);

// The backend's liveness probe hook (window.rs's sweep): the Rust side evals a probe here
// every ~20 s and the page answers through `webview_beat` — two consecutive silent probes
// mean the renderer died or the JS thread is hung, and the backend reloads the window (a
// crashed WebView2 renderer is a gray rectangle forever; wry does not watch for it). Named
// on `window` because the probe script reaches for it by name, and installed before the
// workbench loads so the earliest probes already land. The probe script itself falls back
// to Tauri's injected IPC bridge, so pages without this hook answer too.
declare global {
	interface Window {
		__ggsAliveProbe?: () => void;
	}
}
window.__ggsAliveProbe = () => { void webviewBeat().catch(() => undefined); };

function showBootError(message: string): void {
	const errorEl = document.getElementById('boot-error');
	if (errorEl) {
		errorEl.textContent = message;
		errorEl.hidden = false;
	}
}

// Tauri injects the IPC bridge before any page script runs; its absence means a plain
// browser opened the dev server's root - the workbench is the desktop window's content
// and has no backend to boot against there.
if (!tauriBridgePresent()) {
	showBootError('The workbench needs the desktop backend - run "npx tauri dev", or open /dev/dev-harness.html for the scripted harness.');
} else {
	// Fetch and parse the workbench chunk in parallel with reading `~/.ggs/settings.json`
	// so the settings IPC round-trip never stalls module loading. `initSettings()` and
	// `primeDeviceShell()` still run before `bootWorkbench()` constructs any UI, so menus,
	// views, theme, and device mode all see the persisted settings on first paint.
	const workbenchPromise = import('./workbench');
	Promise.all([loadSettingsFile(), workbenchPromise])
		.then(([, { bootWorkbench }]) => {
			initSettings();
			return primeDeviceShell().then(() => bootWorkbench());
		})
		// The phone/tablet layouts adopt the workbench's own elements — installed once the
		// shell's first frame is up (a no-op while the mode is Auto).
		.then(() => installDeviceShell())
		.catch((error) => {
			// Even on failure the user should see more than a blank window.
			showBootError(`The workbench failed to start: ${String(error)}`);
			void bootReady().catch(() => undefined);
			throw error;
		});

	// The desktop's own remote-shaped halves (the mirror host, the asset protocol, the
	// workbench sync) install before the workbench loads — the composition root's wiring.
	installDesktopRemoteHooks();

	void bootStage('boot module ran', performance.now()).catch((e) => console.error('boot_stage failed:', e));
}
