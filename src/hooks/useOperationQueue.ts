import { useCallback, useEffect, useRef, useState } from "react";
import type { OperationAction } from "../lib/types";

export interface QueuedOperation {
  /** Package id, or "*" for whole-catalogue operations. */
  id: string;
  action: OperationAction;
  /** What to call it in messages once it runs. */
  name: string;
  run: () => Promise<unknown>;
}

/**
 * Serialises winget operations.
 *
 * Windows Installer refuses to run two MSIs at once, so firing several installs
 * together makes them fail each other. Everything the user starts goes
 * through here and runs one at a time, in order.
 *
 * Every returned function keeps its identity for the life of the component.
 * The object around them does not, so callers should destructure it rather than
 * list it as a dependency.
 */
export function useOperationQueue(onStart: (op: QueuedOperation) => void) {
  const [pending, setPending] = useState<string[]>([]);
  const queue = useRef<QueuedOperation[]>([]);
  const active = useRef<string | null>(null);
  const disposed = useRef(false);
  const startRef = useRef(onStart);
  startRef.current = onStart;

  useEffect(() => {
    disposed.current = false;
    return () => {
      // Abandon anything still queued when the view goes away, so a stale
      // callback cannot fire against an unmounted tree.
      disposed.current = true;
      queue.current = [];
      active.current = null;
    };
  }, []);

  const pump = useCallback(() => {
    if (disposed.current || active.current !== null) return;
    const next = queue.current.shift();
    setPending(queue.current.map((op) => op.id));
    if (!next) return;

    active.current = next.id;
    startRef.current(next);
    // The queue advances from `complete`, driven by winget's own done event,
    // not from this promise — progress must stay on the row until winget says
    // it is finished.
    void next.run().catch(() => {
      active.current = null;
      pump();
    });
  }, []);

  /** Called when an operation reports completion. */
  const complete = useCallback(
    (id: string) => {
      if (active.current === id || active.current === null) {
        active.current = null;
        pump();
      }
    },
    [pump],
  );

  /**
   * Add operations to the queue. One per package: a second operation on a
   * package that is already running or waiting is not added, and its id is
   * returned so the caller can say so.
   */
  const enqueue = useCallback(
    (operations: QueuedOperation | QueuedOperation[]) => {
      const list = Array.isArray(operations) ? operations : [operations];
      const known = new Set([
        ...queue.current.map((op) => op.id),
        ...(active.current ? [active.current] : []),
      ]);
      const refused: string[] = [];
      for (const op of list) {
        if (known.has(op.id)) {
          refused.push(op.id);
          continue;
        }
        known.add(op.id);
        queue.current.push(op);
      }
      setPending(queue.current.map((op) => op.id));
      pump();
      return refused;
    },
    [pump],
  );

  /** Drop an operation that has not started. False if it is not waiting. */
  const remove = useCallback((id: string) => {
    const before = queue.current.length;
    queue.current = queue.current.filter((op) => op.id !== id);
    if (queue.current.length === before) return false;
    setPending(queue.current.map((op) => op.id));
    return true;
  }, []);

  /** Drop everything that has not started, returning the ids dropped. */
  const clear = useCallback(() => {
    const dropped = queue.current.map((op) => op.id);
    queue.current = [];
    setPending([]);
    return dropped;
  }, []);

  /** Nothing running and nothing waiting. */
  const isIdle = useCallback(
    () => active.current === null && queue.current.length === 0,
    [],
  );

  return { enqueue, complete, remove, clear, isIdle, pending };
}
