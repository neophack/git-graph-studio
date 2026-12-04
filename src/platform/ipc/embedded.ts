// Typed Tauri IPC wrappers for Module 25 (Embedded Formats): `.map`, `.hex`/`.srec`/`.uf2`,
// `.svd`, `.config`/`defconfig`/`Kconfig`, `.itb`/`.its`, `.mf4`/`.mdf`, `.a2l`, `.pcap`/`.pcapng`.

import { invoke } from '@tauri-apps/api/core';

export interface MapRegion {
	name: string;
	origin: number;
	length: number;
	used: number;
	attributes: string;
}

export interface MapSection {
	name: string;
	vma: number;
	lma: number;
	size: number;
	region?: string;
	kind: string;
}

export interface MapObjectUsage {
	object: string;
	archive?: string;
	code: number;
	rodata: number;
	data: number;
	bss: number;
	other: number;
	total: number;
}

export interface MapSymbol {
	name: string;
	address: number;
	size: number;
	section: string;
	object: string;
}

export interface MapDiscarded {
	section: string;
	size: number;
	object: string;
}

export interface MapDocument {
	format: string;
	toolchain: string;
	fileBytes: number;
	totalRom: number;
	totalRam: number;
	totalOther: number;
	regions: MapRegion[];
	sections: MapSection[];
	objects: MapObjectUsage[];
	symbols: MapSymbol[];
	discardedCount: number;
	discardedBytes: number;
	discarded: MapDiscarded[];
	warnings: string[];
}

export interface FirmwareSegment {
	address: number;
	size: number;
	crc32: number;
	previewHex: string;
}

export interface FirmwareDocument {
	format: string;
	variant: string;
	fileBytes: number;
	payloadBytes: number;
	recordCount: number;
	minAddress?: number;
	maxAddress?: number;
	entryPoint?: number;
	headerText?: string;
	familyId?: string;
	checksumErrors: number;
	segments: FirmwareSegment[];
	warnings: string[];
}

export interface SvdEnumValue {
	name: string;
	value: number;
	description: string;
}

export interface SvdField {
	name: string;
	description: string;
	bitOffset: number;
	bitWidth: number;
	access: string;
	enums: SvdEnumValue[];
}

export interface SvdRegister {
	name: string;
	description: string;
	addressOffset: number;
	absoluteAddress: number;
	size: number;
	access: string;
	resetValue: number;
	fields: SvdField[];
}

export interface SvdPeripheral {
	name: string;
	groupName: string;
	description: string;
	baseAddress: number;
	derivedFrom?: string;
	interrupts: { name: string; value: number; description: string }[];
	registers: SvdRegister[];
}

export interface SvdDocument {
	format: string;
	schemaVersion: string;
	deviceName: string;
	version: string;
	description: string;
	cpu?: { name: string; revision: string; endian: string; mpuPresent: boolean; fpuPresent: boolean; nvicPrioBits: number };
	fileBytes: number;
	peripheralCount: number;
	registerCount: number;
	fieldCount: number;
	peripherals: SvdPeripheral[];
}

export interface KconfigEntry {
	symbol: string;
	state: string;
	value: string;
	section: string;
	line: number;
	dependsOn?: string[];
	selects?: string[];
}

export interface KconfigDocument {
	format: string;
	banner?: string;
	fileBytes: number;
	totalEntries: number;
	enabledY: number;
	enabledM: number;
	disabledN: number;
	valueEntries: number;
	entries: KconfigEntry[];
}

export interface FitDocument {
	format: string;
	sourceKind: string;
	fileBytes: number;
	description: string;
	timestamp?: number;
	defaultConfig?: string;
	images: {
		name: string;
		description: string;
		imageType: string;
		arch: string;
		os: string;
		compression: string;
		loadAddress?: number;
		entryAddress?: number;
		dataSize?: number;
		dataOffset?: number;
		hashes: { name: string; algo: string; value: string }[];
		signatures: { name: string; algo: string; keyNameHint: string; signImages: string[] }[];
	}[];
	configurations: {
		name: string;
		description: string;
		kernel?: string;
		fdt?: string;
		ramdisk?: string;
		firmware?: string;
		loadables: string[];
		signatures: { name: string; algo: string; keyNameHint: string; signImages: string[] }[];
	}[];
}

export interface MdfChannel {
	name: string;
	unit: string;
	channelType: string;
	dataType: string;
	bitOffset: number;
	bitCount: number;
	sampleCount: number;
	min?: number;
	max?: number;
	avg?: number;
	preview: number[];
}

export interface MdfDocument {
	format: string;
	version: string;
	versionNum: number;
	programId: string;
	fileBytes: number;
	startTime?: string;
	author?: string;
	comment?: string;
	groupCount: number;
	channelCount: number;
	groups: { index: number; name: string; cycleCount: number; recordBytes: number; channels: MdfChannel[] }[];
	warnings: string[];
}

export interface A2lDocument {
	format: string;
	asap2Version: string;
	projectName: string;
	moduleName: string;
	fileBytes: number;
	measurementCount: number;
	characteristicCount: number;
	axisPtsCount: number;
	compuMethodCount: number;
	recordLayoutCount: number;
	measurements: {
		name: string;
		description: string;
		dataType: string;
		conversion: string;
		lowerLimit: number;
		upperLimit: number;
		ecuAddress?: number;
		physUnit?: string;
		symbolLink?: string;
	}[];
	characteristics: {
		name: string;
		description: string;
		kind: string;
		address: number;
		deposit: string;
		conversion: string;
		lowerLimit: number;
		upperLimit: number;
		physUnit?: string;
		symbolLink?: string;
	}[];
	axisPts: {
		name: string;
		description: string;
		address: number;
		inputQuantity: string;
		deposit: string;
		conversion: string;
		maxAxisPoints: number;
		lowerLimit: number;
		upperLimit: number;
	}[];
	compuMethods: {
		name: string;
		description: string;
		conversionType: string;
		format: string;
		unit: string;
		coeffs: number[];
	}[];
}

export interface PcapDocument {
	format: string;
	version: string;
	fileBytes: number;
	linkType: string;
	totalPackets: number;
	totalCapturedBytes: number;
	durationSecs: number;
	protocols: { protocol: string; packets: number; bytes: number }[];
	packets: {
		index: number;
		timestampSecs: number;
		capturedLen: number;
		originalLen: number;
		protocol: string;
		src: string;
		dst: string;
		info: string;
		previewHex: string;
	}[];
	truncated: boolean;
	warnings: string[];
}

export type EmbeddedOpenResult =
	| { kind: 'map'; doc: MapDocument }
	| { kind: 'firmware'; doc: FirmwareDocument }
	| { kind: 'svd'; doc: SvdDocument }
	| { kind: 'kconfig'; doc: KconfigDocument }
	| { kind: 'fit'; doc: FitDocument }
	| { kind: 'mdf'; doc: MdfDocument }
	| { kind: 'a2l'; doc: A2lDocument }
	| { kind: 'pcap'; doc: PcapDocument };

export interface MapNamedDelta {
	name: string;
	left: number;
	right: number;
	delta: number;
}

export interface MapDiff {
	leftToolchain: string;
	rightToolchain: string;
	romDelta: number;
	ramDelta: number;
	leftRom: number;
	rightRom: number;
	leftRam: number;
	rightRam: number;
	sectionDeltas: MapNamedDelta[];
	objectDeltas: MapNamedDelta[];
	symbolDeltas: MapNamedDelta[];
}

export interface FirmwareDiffRegion {
	address: number;
	size: number;
	kind: string;
}

export interface FirmwareDiff {
	leftFormat: string;
	rightFormat: string;
	leftPayloadBytes: number;
	rightPayloadBytes: number;
	payloadDelta: number;
	changedBytes: number;
	addedBytes: number;
	removedBytes: number;
	regions: FirmwareDiffRegion[];
}

export interface KconfigDiffItem {
	symbol: string;
	kind: string;
	leftValue?: string;
	rightValue?: string;
	section: string;
}

export interface KconfigDiff {
	added: number;
	removed: number;
	enabled: number;
	disabled: number;
	changed: number;
	items: KconfigDiffItem[];
}

export const embeddedOpen = (path: string) => invoke<EmbeddedOpenResult>('embedded_open', { path });
export const embeddedMapDiff = (leftPath: string, rightPath: string) =>
	invoke<MapDiff>('embedded_map_diff', { leftPath, rightPath });
export const embeddedFirmwareDiff = (leftPath: string, rightPath: string) =>
	invoke<FirmwareDiff>('embedded_firmware_diff', { leftPath, rightPath });
export const embeddedKconfigDiff = (leftPath: string, rightPath: string) =>
	invoke<KconfigDiff>('embedded_kconfig_diff', { leftPath, rightPath });
