import { describe, expect, it } from "vitest";
import rustSource from "../../src-tauri/src/error.rs?raw";
import { errorMessage, needsElevation, toWingetError } from "./errors";
import type { WingetError } from "./types";

describe("toWingetError", () => {
  it("passes through a structured backend error", () => {
    const error = { kind: "NeedsElevation" } as const;
    expect(toWingetError(error)).toEqual(error);
  });

  it("wraps anything unrecognised as an Io error", () => {
    expect(toWingetError("boom")).toEqual({ kind: "Io", detail: "boom" });
    expect(toWingetError(new Error("nope")).kind).toBe("Io");
  });
});

describe("errorMessage", () => {
  it("produces a message for every variant it is given", () => {
    const samples = [
      { kind: "NotInstalled" },
      { kind: "NotFound" },
      { kind: "NeedsElevation" },
      { kind: "SourceBusy" },
      { kind: "HashMismatch" },
      { kind: "Cancelled" },
      { kind: "Timeout", detail: 60 },
      { kind: "Network", detail: "dns failure" },
      { kind: "CommandFailed", detail: { code: 5, message: "denied" } },
      { kind: "Unsupported", detail: { found: "1.2", minimum: "1.6" } },
      { kind: "InvalidId", detail: "starts with a dash" },
      { kind: "InvalidQuery", detail: "too long" },
    ] as const;

    for (const sample of samples) {
      const message = errorMessage(sample);
      expect(message).toBeTruthy();
      // A missing translation would leak the raw lookup key.
      expect(message.startsWith("error.")).toBe(false);
    }
  });

  it("appends winget's own text when there is some", () => {
    expect(
      errorMessage({ kind: "CommandFailed", detail: { code: 1, message: "denied" } }),
    ).toContain("denied");
  });
});

describe("classifiers", () => {
  it("identifies elevation errors", () => {
    expect(needsElevation({ kind: "NeedsElevation" })).toBe(true);
    expect(needsElevation({ kind: "NotFound" })).toBe(false);
  });
});

describe("WingetError", () => {
  it("has the same variants as the Rust enum", () => {
    // A record rather than a list: the compiler rejects it if a kind declared in
    // types.ts is missing here, and the assertion covers the other direction.
    const declared: Record<WingetError["kind"], true> = {
      NotInstalled: true,
      Unsupported: true,
      NotFound: true,
      NeedsElevation: true,
      SourceBusy: true,
      Network: true,
      HashMismatch: true,
      NoApplicableInstaller: true,
      NoUpdateAvailable: true,
      Cancelled: true,
      Timeout: true,
      InvalidId: true,
      InvalidQuery: true,
      CommandFailed: true,
      Io: true,
    };

    const body = /pub enum WingetError \{([\s\S]*?)\n\}/.exec(rustSource)?.[1] ?? "";
    const variants = [...body.matchAll(/^ {4}([A-Z]\w+)/gm)].map((m) => m[1]);
    expect(variants.length).toBeGreaterThan(0);
    expect(variants.sort()).toEqual(Object.keys(declared).sort());
  });
});
