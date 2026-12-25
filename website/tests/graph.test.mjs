import assert from "node:assert/strict";
import test from "node:test";
import { Journal, canRun, initialState, mergeSource, run, switchTo } from "../graph.js";

test("a commit lands on the current branch only", () => {
  const before = initialState();
  const after = run(before, "commit").state;
  assert.equal(after.commits.length, before.commits.length + 1);
  assert.deepEqual(after.commits.at(-1).parents, [7]);
  assert.equal(after.branches.find((branch) => branch.name === "main").commit, 5);
});

test("a merge has two parents, removes the side branch and goes to main", () => {
  const after = run(initialState(), "merge").state;
  assert.deepEqual(after.commits.at(-1).parents, [5, 7]);
  assert.deepEqual(after.branches.map((branch) => branch.name), ["main"]);
  assert.equal(after.head, "main");
});

test("actions that do not apply are refused", () => {
  const merged = run(initialState(), "merge").state;
  assert.equal(canRun(merged, "merge"), false);
  assert.equal(run(merged, "merge"), null);
  const wrecked = run(merged, "wreck").state;
  assert.equal(run(wrecked, "wreck"), null);
  assert.equal(run(wrecked, "unknown"), null);
  assert.equal(switchTo(wrecked, "main"), null);
  assert.equal(switchTo(wrecked, "missing"), null);
});

test("a branch without commits of its own cannot be merged", () => {
  const merged = run(initialState(), "merge").state;
  const branched = run(merged, "branch").state;
  assert.equal(mergeSource(branched), undefined);
  const nested = run(run(initialState(), "branch").state, "merge").state;
  assert.equal(mergeSource(nested), undefined);
});

test("there are at most two side branches", () => {
  const full = run(initialState(), "branch").state;
  assert.equal(full.branches.length, 3);
  assert.equal(run(full, "branch"), null);
});

test("undo brings back everything a reset dropped", () => {
  const journal = new Journal(initialState());
  journal.record(run(journal.state, "commit"));
  const before = structuredClone(journal.state);
  journal.record(run(journal.state, "wreck"));
  assert.equal(journal.state.commits.length, 1);
  assert.equal(journal.undo(), true);
  assert.deepEqual(journal.state, before);
  assert.equal(journal.redo(), true);
  assert.equal(journal.state.commits.length, 1);
});

test("a new step drops what could be redone, and the ends are safe", () => {
  const journal = new Journal(initialState());
  assert.equal(journal.undo(), false);
  assert.equal(journal.redo(), false);
  assert.equal(journal.record(null), false);
  journal.record(run(journal.state, "wreck"));
  journal.undo();
  journal.record(run(journal.state, "commit"));
  assert.equal(journal.canRedo, false);
  assert.equal(journal.steps.length, 1);
});

test("any sequence keeps every parent and branch pointing at an existing, earlier commit", () => {
  const actions = ["commit", "branch", "merge", "wreck"];
  let seed = 7;
  let state = initialState();
  for (let step = 0; step < 3000; step += 1) {
    seed = (seed * 48271) % 2147483647;
    // A reset is rare, so that long histories are covered too
    const action = seed % 40 === 0 ? "wreck" : actions[seed % 3];
    state = run(state, action)?.state ?? state;
    const byId = new Map(state.commits.map((commit) => [commit.id, commit]));
    assert.equal(byId.size, state.commits.length);
    for (const commit of state.commits) {
      for (const parent of commit.parents) {
        assert.ok(byId.get(parent).column < commit.column);
      }
    }
    for (const branch of state.branches) {
      assert.ok(byId.has(branch.commit));
    }
    assert.ok(state.branches.some((branch) => branch.name === state.head));
  }
});

test("going to a step keeps the later ones for redo", () => {
  const journal = new Journal(initialState());
  journal.record(run(journal.state, "commit"));
  journal.record(run(journal.state, "wreck"));
  const wrecked = journal.state;
  assert.equal(journal.goTo(0), true);
  assert.deepEqual(journal.state, initialState());
  assert.equal(journal.canUndo, false);
  assert.equal(journal.goTo(2), true);
  assert.equal(journal.state, wrecked);
  for (const count of [2, -1, 3, 0.5]) {
    assert.equal(journal.goTo(count), false);
  }
  assert.equal(journal.state, wrecked);
});
