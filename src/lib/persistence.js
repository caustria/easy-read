// One writer queue per application window: a slow or failed disk write must
// never allow an older checkpoint to overwrite a newer one.
export function createWriteQueue() {
  /** @type {Promise<unknown>} */
  let tail = Promise.resolve();
  return {
    /** @template T @param {() => Promise<T>} operation */
    enqueue(operation) {
      const result = tail.then(operation);
      // Keep the queue usable after a failed write, but report that failure to
      // the caller that supplied the operation.
      tail = result.catch(() => {});
      return result;
    },
    drain() {
      return tail;
    },
  };
}

/**
 * @template {Record<string, string | number | null>} T
 * @param {ReturnType<typeof createWriteQueue>} queue
 * @param {(checkpoint: T) => Promise<unknown>} write
 */
export function createCheckpointWriter(queue, write) {
  /** @type {T | null} */
  let confirmed = null;
  return (/** @type {T} */ checkpoint) => queue.enqueue(async () => {
    if (confirmed && Object.keys(checkpoint).every(key => confirmed?.[key] === checkpoint[key])) return;
    await write(checkpoint);
    confirmed = checkpoint;
  });
}

export function createBookLoadGate() {
  let version = 0;
  return {
    begin() { return ++version; },
    /** @param {number} request */
    isCurrent(request) { return request === version; },
    canAutoResume() { return version === 0; },
  };
}

/**
 * @param {() => Promise<void>} persist
 * @param {(error: unknown) => Promise<boolean>} confirmDiscard
 * @param {() => boolean} stillCurrent
 * @param {boolean} [alreadyApproved]
 * @returns {Promise<"saved" | "discard" | "cancel">}
 */
export async function prepareBookSwitch(persist, confirmDiscard, stillCurrent, alreadyApproved = false) {
  try {
    await persist();
    return stillCurrent() ? "saved" : "cancel";
  } catch (err) {
    if (!stillCurrent()) return "cancel";
    if (alreadyApproved) return "discard";
    const confirmed = await confirmDiscard(err);
    return confirmed && stillCurrent() ? "discard" : "cancel";
  }
}
