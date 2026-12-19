import test from "node:test";
import assert from "node:assert/strict";
import { createBookLoadGate, createCheckpointWriter, createWriteQueue, prepareBookSwitch } from "../src/lib/persistence.js";

function deferred() {
  let resolve;
  const promise = new Promise(done => { resolve = done; });
  return { promise, resolve };
}

test("a newer book cannot overtake the outgoing book's slow scroll checkpoint", async () => {
  const queue = createWriteQueue();
  const oldDiskWrite = deferred();
  const calls = [];
  const old = { filePath: "old.txt", pageIndex: 3, scrollTop: 423.5 };
  const next = { filePath: "new.txt", pageIndex: 0, scrollTop: 0 };
  const save = createCheckpointWriter(queue, async checkpoint => {
    calls.push(checkpoint);
    if (checkpoint === old) await oldDiskWrite.promise;
  });

  const beforeSwitch = save(old);
  const newBook = save(next);
  await Promise.resolve();
  assert.deepEqual(calls, [old]);
  oldDiskWrite.resolve();
  await beforeSwitch;
  await newBook;
  assert.deepEqual(calls, [old, next]);
});

test("a rejected checkpoint is retried and only skips after confirmation", async () => {
  const queue = createWriteQueue();
  let attempts = 0;
  const save = createCheckpointWriter(queue, async () => {
    if (++attempts === 1) throw new Error("drive disconnected");
  });
  const position = { filePath: "book.txt", pageIndex: 4, scrollTop: 500 };
  await assert.rejects(save(position), /drive disconnected/);
  await save(position);
  await save({ ...position });
  assert.equal(attempts, 2);
  await save({ ...position, scrollTop: 508.5 });
  assert.equal(attempts, 3);
});

test("drain waits on outstanding edits after another write fails", async () => {
  const queue = createWriteQueue();
  const annotation = deferred();
  const failedWrite = queue.enqueue(async () => { throw new Error("write failed"); });
  const pendingEdit = queue.enqueue(() => annotation.promise);
  let drained = false;
  const closing = queue.drain().then(() => { drained = true; });
  await assert.rejects(failedWrite);
  assert.equal(drained, false);
  annotation.resolve();
  await pendingEdit;
  await closing;
  assert.equal(drained, true);
});

test("a late startup state result cannot replace an explicitly opened book", async () => {
  const gate = createBookLoadGate();
  const startup = deferred();
  const resume = startup.promise.then(previous => gate.canAutoResume() ? previous : null);
  const explicit = gate.begin();
  startup.resolve("previous-book.epub");
  assert.equal(await resume, null);
  assert.equal(gate.isCurrent(explicit), true);
});

test("failed outgoing save can keep reading or switch after explicit consent", async () => {
  const fail = async () => { throw new Error("portable drive disconnected"); };
  assert.equal(await prepareBookSwitch(fail, async () => false, () => true), "cancel");
  assert.equal(await prepareBookSwitch(fail, async () => true, () => true), "discard");
  assert.equal(await prepareBookSwitch(fail, async () => {
    assert.fail("do not ask twice for the same switch");
  }, () => true, true), "discard");
});

test("a newer open supersedes an earlier unanswered switch confirmation", async () => {
  const gate = createBookLoadGate();
  const first = gate.begin();
  const confirm = deferred();
  const showing = deferred();
  const switchBook = prepareBookSwitch(async () => { throw new Error("no disk"); }, () => {
    showing.resolve();
    return confirm.promise;
  }, () => gate.isCurrent(first));
  await showing.promise;
  gate.begin();
  confirm.resolve(true);
  assert.equal(await switchBook, "cancel");
});
