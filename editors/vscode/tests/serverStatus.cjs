const assert = require('node:assert/strict');
const { test } = require('node:test');
const { ServerStatusTracker, statusLabel } = require('../out/serverStatus.js');
const { declarationProject } = require('../out/editorOptions.js');

const a = 'file:///Test/A/First.psc';
const b = 'file:///Test/B/Second.psc';
const loading = { project: 'a', manifest: 'file:///Test/A/folio.toml',
  state: 'loading', phase: 'Declarations', message: 'Reading APIs', completed: 12, total: 40, generation: 7 };
const ready = { project: 'b', manifest: 'file:///Test/B/folio.toml',
  state: 'ready', phase: 'Ready', message: 'Ready', generation: 1 };

test('project progress and generations are scoped to the owner of each document', () => {
  const tracker = new ServerStatusTracker();
  tracker.assign(a, 'a');
  tracker.assign(b, 'b');
  assert.equal(tracker.accept(loading), true);
  assert.equal(tracker.accept(ready), true);
  assert.match(statusLabel(tracker.status(a)), /Reading APIs.*12\/40/);
  assert.equal(tracker.accept({ ...loading, state: 'ready', generation: 6 }), false);
  assert.equal(tracker.status(a).state, 'loading');
  assert.equal(tracker.status(b).state, 'ready');
  assert.equal(tracker.deferAutomaticFeatures(a), true);
  assert.equal(tracker.deferAutomaticFeatures(b), false);
  assert.equal(tracker.accept({ ...loading, state: 'error', message: 'Cannot read manifest' }), true);
  assert.equal(tracker.status(a).state, 'error');
  assert.equal(tracker.status(b).state, 'ready');
});

test('a source with no owner can join a project without restarting the process', () => {
  const tracker = new ServerStatusTracker();
  assert.equal(tracker.owner(a), undefined);
  tracker.assign(a, null, 'Source outside the project');
  assert.equal(tracker.reason(a), 'Source outside the project');
  tracker.accept(loading);
  assert.equal(tracker.owner(a), null);
  assert.equal(tracker.deferAutomaticFeatures(a), true);
  assert.equal(tracker.status(a), undefined);
  tracker.assign(a, 'a');
  assert.equal(tracker.reason(a), undefined);
  assert.equal(tracker.status(a), loading);
  tracker.forget(a);
  assert.equal(tracker.owner(a), undefined);
});

test('semantic features and pending declarations unlock before checks finish and only once', () => {
  const tracker = new ServerStatusTracker();
  tracker.assign(b, 'b');
  const publications = [];
  const onReady = (project, generation) => publications.push({ project, generation });
  const checking = { ...ready, phase: 'checking' };
  assert.equal(tracker.accept(checking, onReady), true);
  assert.equal(tracker.deferAutomaticFeatures(b), false);
  assert.deepEqual(publications, [{ project: 'b', generation: 1 }]);
  const issues = { ...ready, phase: 'issues' };
  assert.equal(tracker.accept(issues, onReady), true);
  assert.notEqual(statusLabel(issues), statusLabel(checking));
  assert.equal(tracker.accept(checking, onReady), false);
  assert.equal(tracker.forManifest((uri) => uri === ready.manifest), issues);
  assert.equal(publications.length, 1);
  tracker.accept({ ...checking, generation: 2 }, onReady);
  const checked = { ...ready, phase: 'checked', generation: 2 };
  tracker.accept(checked, onReady);
  assert.notEqual(statusLabel(checked), statusLabel(issues));
  assert.equal(publications.length, 2);
});

test('reconnecting remembers only open declaration projects across stop and start', () => {
  const tracker = new ServerStatusTracker();
  tracker.accept(loading);
  tracker.accept(ready);
  const open = ['folio-declaration:/a/Actor.psc', 'folio-declaration:/a/Spell.psc'];
  tracker.reset(open);
  tracker.reset(open);
  assert.deepEqual(tracker.declarationManifests, [loading.manifest]);
  assert.equal(tracker.status(open[0]), undefined);
  tracker.remove('a');
  tracker.reset(open);
  assert.deepEqual(tracker.declarationManifests, []);
});

test('same-name declarations use the project encoded in their virtual URI', () => {
  const tracker = new ServerStatusTracker();
  tracker.accept(loading);
  tracker.accept(ready);
  assert.equal(tracker.status('folio-declaration:/a/Actor.psc'), loading);
  assert.equal(tracker.status('folio-declaration:/b/Actor.psc'), ready);
  assert.equal(declarationProject('folio-declaration:/../Actor.psc'), undefined);
  tracker.remove('a');
  assert.equal(tracker.status('folio-declaration:/a/Actor.psc'), undefined);
  assert.equal(tracker.status('folio-declaration:/b/Actor.psc'), ready);
});

test('reconnecting clears ownership and accepts a restarted generation', () => {
  const tracker = new ServerStatusTracker();
  tracker.assign(a, 'a');
  tracker.accept(loading);
  tracker.reset();
  assert.equal(tracker.owner(a), undefined);
  assert.equal(tracker.accept({ ...loading, generation: 0 }), true);
});

test('malformed progress does not corrupt the current status', () => {
  const tracker = new ServerStatusTracker();
  tracker.assign(a, 'a');
  tracker.accept(loading);
  for (const invalid of [null, {}, { ...loading, project: '' }, { ...loading, generation: -1 },
    { ...loading, state: 'connected' }, { ...loading, total: '40' }, { ...loading, completed: -1 }]) {
    assert.equal(tracker.accept(invalid), false);
  }
  assert.equal(tracker.status(a), loading);
});
