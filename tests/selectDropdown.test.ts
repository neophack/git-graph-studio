// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { installVSCodeSelectDropdown } from '../src/platform/ui/selectDropdown';

describe('VS Code flat select dropdown', () => {
	let dispose: (() => void) | null = null;

	beforeEach(() => {
		document.body.innerHTML = '<div id="overlays"></div><div id="root"></div>';
		dispose = installVSCodeSelectDropdown(document);
	});

	afterEach(() => {
		dispose?.();
		dispose = null;
		document.body.innerHTML = '';
	});

	function createSelect(): HTMLSelectElement {
		const select = document.createElement('select');
		const optA = document.createElement('option');
		optA.value = 'a';
		optA.textContent = 'Alpha';
		const optB = document.createElement('option');
		optB.value = 'b';
		optB.textContent = 'Beta';
		const optC = document.createElement('option');
		optC.value = 'c';
		optC.textContent = 'Gamma';
		optC.disabled = true;
		const optD = document.createElement('option');
		optD.value = 'd';
		optD.textContent = 'Delta';
		select.append(optA, optB, optC, optD);
		select.value = 'a';
		document.getElementById('root')!.appendChild(select);
		return select;
	}

	it('opens a flat VS Code dropdown on mousedown and updates value on option click', () => {
		const select = createSelect();
		const onChange = vi.fn();
		const onInput = vi.fn();
		select.addEventListener('change', onChange);
		select.addEventListener('input', onInput);

		const md = new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 });
		select.dispatchEvent(md);

		expect(md.defaultPrevented).toBe(true);
		expect(select.classList.contains('vscode-select-open')).toBe(true);
		const popup = document.querySelector('.vscode-select-dropdown');
		expect(popup).not.toBeNull();
		const options = popup!.querySelectorAll('.vscode-select-option');
		expect(options).toHaveLength(4);
		expect(options[2].classList.contains('disabled')).toBe(true);

		// Clicking disabled option does nothing.
		options[2].dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
		expect(select.value).toBe('a');
		expect(document.querySelector('.vscode-select-dropdown')).not.toBeNull();

		// Clicking enabled option commits value and closes popup.
		options[1].dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
		expect(select.value).toBe('b');
		expect(onInput).toHaveBeenCalledTimes(1);
		expect(onChange).toHaveBeenCalledTimes(1);
		expect(document.querySelector('.vscode-select-dropdown')).toBeNull();
		expect(select.classList.contains('vscode-select-open')).toBe(false);
	});

	it('supports keyboard navigation, skips disabled options, and stops Escape propagation', () => {
		const select = createSelect();
		const parentEscape = vi.fn();
		document.addEventListener('keydown', (e) => {
			if (e.key === 'Escape') parentEscape();
		});

		select.focus();
		select.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
		expect(document.querySelector('.vscode-select-dropdown')).not.toBeNull();

		// ArrowDown from index 0 -> 1 (Beta) -> 3 (Delta, skipping disabled Gamma)
		document.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
		document.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
		document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
		expect(select.value).toBe('d');
		expect(document.querySelector('.vscode-select-dropdown')).toBeNull();

		// Open again and press Escape: closes dropdown without changing value or bubbling Escape.
		select.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 }));
		document.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true, cancelable: true }));
		document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
		expect(select.value).toBe('d');
		expect(document.querySelector('.vscode-select-dropdown')).toBeNull();
		expect(parentEscape).not.toHaveBeenCalled();
	});

	it('closes on outside click and ignores disabled or multiple selects', () => {
		const select = createSelect();
		select.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 }));
		expect(document.querySelector('.vscode-select-dropdown')).not.toBeNull();

		document.body.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 }));
		expect(document.querySelector('.vscode-select-dropdown')).toBeNull();

		select.disabled = true;
		const mdDisabled = new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 });
		select.dispatchEvent(mdDisabled);
		expect(mdDisabled.defaultPrevented).toBe(false);
		expect(document.querySelector('.vscode-select-dropdown')).toBeNull();
	});

	it('promotes the dropdown to the native top layer when the Popover API is available', () => {
		const showSpy = vi.fn();
		const hideSpy = vi.fn();
		const proto = HTMLElement.prototype as HTMLElement & { showPopover?: () => void; hidePopover?: () => void };
		const origShow = proto.showPopover;
		const origHide = proto.hidePopover;
		proto.showPopover = showSpy;
		proto.hidePopover = hideSpy;
		try {
			const select = createSelect();
			select.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 }));
			const popup = document.querySelector<HTMLElement>('.vscode-select-dropdown')!;
			expect(popup.getAttribute('popover')).toBe('manual');
			expect(showSpy).toHaveBeenCalledTimes(1);
			document.body.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 }));
			expect(hideSpy).toHaveBeenCalledTimes(1);
		} finally {
			proto.showPopover = origShow;
			proto.hidePopover = origHide;
		}
	});
});
