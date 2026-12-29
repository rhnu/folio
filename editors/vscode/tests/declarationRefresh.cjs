const assert = require('node:assert/strict');
const { test } = require('node:test');
const { DeclarationRefresh } = require('../out/declarationRefresh.js');

const actor = 'folio-declaration:/a/Actor.psc';
const quest = 'folio-declaration:/a/Quest.psc';
const other = 'folio-declaration:/b/Actor.psc';
const open = [actor, quest, other];
const superseded = { code: -32800 };

test('a burst of project generations notifies each affected open declaration once', () => {
  const refresh = new DeclarationRefresh();
  assert.equal(refresh.request('a', 4), true);
  assert.equal(refresh.request('b', 1), true);
  assert.equal(refresh.request('a', 5), true);
  assert.equal(refresh.request('a', 5), false);
  assert.equal(refresh.request('a', 3), false);
  assert.deepEqual(refresh.notifications(open), open);
  assert.deepEqual(refresh.notifications(open), []);
  assert.equal(refresh.request('b', 1), false);
  assert.equal(refresh.request('b', 2), true);
  assert.deepEqual(refresh.notifications(open), [other]);
});

test('reconnecting invalidates old responses and accepts restarted generations', () => {
  const refresh = new DeclarationRefresh();
  refresh.ready('a', 20);
  refresh.request('a', 20);
  refresh.notifications(open);
  const old = refresh.begin(actor);
  const initial = refresh.begin(other);
  refresh.reset();
  assert.deepEqual(refresh.notifications(open), []);
  assert.equal(refresh.request('a', 1), true);
  assert.deepEqual(refresh.notifications(open), [actor, quest]);
  const current = refresh.begin(actor);
  assert.equal(refresh.complete(initial), false);
  assert.equal(refresh.fail(old, superseded, false), 'cancel');
  assert.equal(refresh.fail(current, superseded, false), 'cancel');
  assert.equal(refresh.ready('a', 2), true);
  assert.deepEqual(refresh.notifications(open), [actor]);
});

test('removal retires the old API and re-creation can refresh it independently', () => {
  const refresh = new DeclarationRefresh();
  refresh.request('b', 5);
  refresh.request('a', 4);
  refresh.notifications(open);
  const obsolete = refresh.begin(actor);
  refresh.fail(refresh.begin(quest), superseded, false);
  refresh.remove('a');
  assert.equal(refresh.complete(obsolete), false);
  assert.deepEqual(refresh.notifications(open), [actor, quest]);
  const removal = refresh.begin(actor);
  assert.equal(refresh.complete(refresh.begin(quest)), true);
  assert.equal(refresh.ready('a', 1), false);
  assert.equal(refresh.request('a', 1), true);
  assert.equal(refresh.complete(removal), false);
  assert.deepEqual(refresh.notifications(open), [actor, quest]);
  assert.equal(refresh.request('b', 4), false);
});

test('malformed generations cannot suppress a later valid refresh', () => {
  const refresh = new DeclarationRefresh();
  for (const generation of [-1, 1.5, NaN, Infinity, '3', null]) {
    assert.equal(refresh.request('a', generation), false);
  }
  assert.deepEqual(refresh.notifications(open), []);
  assert.equal(refresh.request('a', 0), true);
});

test('a cancelled refresh waits for its own next ready generation without refreshing successful siblings', () => {
  const refresh = new DeclarationRefresh();
  refresh.ready('a', 4);
  refresh.request('a', 4);
  refresh.notifications(open);
  const missed = refresh.begin(actor);
  assert.equal(refresh.complete(refresh.begin(quest)), true);
  assert.equal(refresh.fail(missed, superseded, false), 'cancel');
  assert.equal(refresh.ready('b', 5), false);
  assert.equal(refresh.ready('a', 4), false);
  assert.deepEqual(refresh.notifications(open), []);
  assert.equal(refresh.ready('a', 5), true);
  assert.deepEqual(refresh.notifications(open), [actor]);
  assert.equal(refresh.complete(refresh.begin(actor)), true);
  assert.equal(refresh.ready('a', 6), false);
  assert.deepEqual(refresh.notifications(open), []);
});

test('ready arriving first schedules one retry and skips generations passed before the read starts', () => {
  const refresh = new DeclarationRefresh();
  refresh.request('a', 2);
  refresh.notifications(open);
  const first = refresh.begin(actor);
  assert.equal(refresh.ready('a', 3), false);
  assert.equal(refresh.fail(first, superseded, false), 'retry');
  assert.deepEqual(refresh.notifications(open), [actor]);
  assert.equal(refresh.ready('a', 4), false);
  assert.equal(refresh.fail(refresh.begin(actor), superseded, false), 'cancel');
  assert.equal(refresh.ready('a', 4), false);
  assert.deepEqual(refresh.notifications(open), []);
  assert.equal(refresh.ready('a', 5), true);
  assert.deepEqual(refresh.notifications(open), [actor]);
});

test('user cancellation and close stop retries even when a newer generation is ready', () => {
  const refresh = new DeclarationRefresh();
  refresh.request('a', 3);
  refresh.notifications(open);
  const cancelled = refresh.begin(actor);
  const closed = refresh.begin(quest);
  refresh.ready('a', 4);
  assert.equal(refresh.fail(cancelled, superseded, true), 'cancel');
  refresh.close(quest);
  const reopened = refresh.begin(quest);
  assert.equal(refresh.fail(closed, superseded, false), 'cancel');
  assert.equal(refresh.complete(reopened), true);
  assert.equal(refresh.ready('a', 5), false);
  assert.deepEqual(refresh.notifications(open), []);
  refresh.request('a', 6);
  refresh.close(actor);
  assert.deepEqual(refresh.notifications([quest, other]), [quest]);
});

test('older responses cannot complete a newer refresh or retry after a concurrent read succeeds', () => {
  const refresh = new DeclarationRefresh();
  refresh.request('a', 3);
  refresh.notifications(open);
  const old = refresh.begin(actor);
  refresh.request('a', 4);
  assert.equal(refresh.complete(old), false);
  assert.deepEqual(refresh.notifications(open), [actor, quest]);
  const earlier = refresh.begin(actor);
  const latest = refresh.begin(actor);
  assert.equal(refresh.complete(latest), true);
  refresh.ready('a', 5);
  assert.equal(refresh.fail(earlier, superseded, false), 'cancel');
  assert.deepEqual(refresh.notifications(open), []);
});

test('ordinary failures and initial opens do not trigger generation retries', () => {
  const refresh = new DeclarationRefresh();
  const initial = refresh.begin(other);
  assert.equal(refresh.fail(initial, superseded, false), 'error');
  refresh.request('a', 1);
  refresh.notifications(open);
  assert.equal(refresh.fail(refresh.begin(actor), new Error('invalid response'), false), 'error');
  assert.equal(refresh.ready('a', 2), false);
  assert.equal(refresh.ready('b', 2), false);
  assert.deepEqual(refresh.notifications(open), []);
});

test('a declaration waiting for the first project publication can finish opening', () => {
  const refresh = new DeclarationRefresh();
  const initial = refresh.begin(actor);
  refresh.ready('a', 1);
  refresh.request('a', 1);
  assert.deepEqual(refresh.notifications([other]), []);
  assert.equal(refresh.complete(initial), true);
});
