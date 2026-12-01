// The Workspace Search module's facade: the module's public surface under one import path —
// cross-feature imports resolve here (plan §5.3); the module's own files reach each
// other directly.

export * from './searchView';
export * from './callTree';
export * from './contextView';
export * from './definitionView';
export * from './relationGraph';
export * from './relationPage';
export * from './renameView';
export * from './referencesView';
export * from './symbolDbView';
export * from './symbolWindowView';
