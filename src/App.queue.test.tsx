import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import App from "./App";
import { setLang } from "./i18n";
import type { DoneEvent, Package, ProgressEvent, StartupInfo } from "./lib/types";

const invokeMock = vi.mocked(invoke);
const listenMock = vi.mocked(listen);

// Rendered once per row, so its calls tell which rows were redrawn.
const iconRender = vi.hoisted(() => vi.fn());
vi.mock("./components/PackageIcon", () => ({
  PackageIcon: ({ id }: { id: string }) => {
    iconRender(id);
    return null;
  },
}));

const sendNotification = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: () => Promise.resolve(true),
  requestPermission: vi.fn(),
  sendNotification,
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn().mockResolvedValue("C:/list.json"),
  save: vi.fn(),
}));

const startup: StartupInfo = {
  winget_version: "1.30.0",
  error: null,
  backend: "Cli",
  app_version: "0.1.0",
  log_dir: "C:/logs",
};

const pkg = (name: string, extra: Partial<Package> = {}): Package => ({
  name,
  id: `Test.${name}`,
  version: "1.0",
  available: "2.0",
  source: "winget",
  ...extra,
});

const upgradable = [
  pkg("Alpha"),
  pkg("Bravo"),
  pkg("Charlie"),
  pkg("Discord", { requires_explicit_upgrade: true }),
];

describe("operation queue", () => {
  let handlers: Record<string, (event: { payload: unknown }) => void>;

  const calls = (cmd: string) =>
    invokeMock.mock.calls
      .filter(([name]) => name === cmd)
      .map(([, args]) => (args as { id: string } | undefined)?.id);

  const finish = (id: string, event: Partial<DoneEvent> = {}) =>
    act(() =>
      handlers["winget-done"]({
        payload: { id, action: "upgrade", ok: true, error: null, ...event },
      }),
    );

  const progress = (id: string, percent: number) =>
    act(() =>
      handlers["winget-progress"]({
        payload: {
          id,
          action: "upgrade",
          line: "",
          percent,
          is_stderr: false,
        } satisfies ProgressEvent,
      }),
    );

  const row = (name: string) =>
    within(screen.getByRole("group", { name: `Actions for ${name}` }));

  const goTo = (section: "Discover" | "Installed" | "Updates") =>
    userEvent.click(
      within(screen.getByRole("navigation", { name: "Main sections" })).getByRole(
        "button",
        { name: new RegExp(`^${section}`) },
      ),
    );

  const confirm = async (button: string) =>
    userEvent.click(
      within(await screen.findByRole("dialog")).getByRole("button", { name: button }),
    );

  /** Answer one command differently from the shared table. */
  const answer = (command: string, value: unknown) => {
    const backend = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation((cmd, args) =>
      cmd === command ? Promise.resolve(value) : backend(cmd, args),
    );
  };

  beforeEach(() => {
    invokeMock.mockReset();
    listenMock.mockReset();
    iconRender.mockClear();
    sendNotification.mockClear();
    window.localStorage.clear();
    setLang("en");

    handlers = {};
    listenMock.mockImplementation((event, cb) => {
      handlers[event as string] = cb as (e: { payload: unknown }) => void;
      return Promise.resolve(() => {});
    });
    invokeMock.mockImplementation((cmd: string) => {
      const table: Record<string, unknown> = {
        check_winget: startup,
        list_installed: [pkg("Alpha"), pkg("Bravo")],
        list_upgradable: upgradable,
        search: [],
        cancel: true,
      };
      return Promise.resolve(cmd in table ? table[cmd] : undefined);
    });
  });

  async function open(section: "Updates" | "Installed") {
    render(<App />);
    await goTo(section);
    await screen.findByText("Alpha");
  }

  async function updateAll() {
    await userEvent.click(screen.getByRole("button", { name: "Update all" }));
    const dialog = await screen.findByRole("dialog");
    const items = within(dialog)
      .getAllByRole("listitem")
      .map((li) => li.textContent);
    await userEvent.click(within(dialog).getByRole("button", { name: "Update all" }));
    return items;
  }

  it("updates everything except pinned packages and those winget wants named", async () => {
    window.localStorage.setItem("wingman.pins", JSON.stringify(["Test.Bravo"]));
    await open("Updates");

    expect(await updateAll()).toEqual(["Alpha", "Charlie"]);

    // One at a time: the second only starts once winget reports the first.
    expect(calls("upgrade")).toEqual(["Test.Alpha"]);
    finish("Test.Alpha");
    expect(calls("upgrade")).toEqual(["Test.Alpha", "Test.Charlie"]);
    finish("Test.Charlie");
    expect(calls("upgrade")).toEqual(["Test.Alpha", "Test.Charlie"]);
  });

  it("has nothing to offer when every update is skipped", async () => {
    window.localStorage.setItem(
      "wingman.pins",
      JSON.stringify(["Test.Alpha", "Test.Bravo", "Test.Charlie"]),
    );
    await open("Updates");
    expect(screen.getByRole("button", { name: "Update all" })).toBeDisabled();
  });

  it("keeps going after one update fails", async () => {
    await open("Updates");
    await updateAll();
    finish("Test.Alpha", {
      ok: false,
      error: {
        kind: "CommandFailed",
        detail: { code: 1603, message: "exit code: 1603" },
      },
    });
    expect(calls("upgrade")).toEqual(["Test.Alpha", "Test.Bravo"]);
    expect(screen.getByText(/exit code: 1603/)).toBeInTheDocument();
  });

  it("takes a waiting operation out of the queue without touching the running one", async () => {
    await open("Updates");
    await updateAll();

    await userEvent.click(row("Bravo").getByRole("button", { name: "Cancel" }));
    expect(calls("cancel")).toEqual([]);

    finish("Test.Alpha");
    expect(calls("upgrade")).toEqual(["Test.Alpha", "Test.Charlie"]);
  });

  it("can drop everything that is still waiting", async () => {
    await open("Updates");
    await updateAll();
    expect(screen.getByText("2 operations waiting")).toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: "Cancel waiting" }));
    expect(screen.queryByText(/operations? waiting/)).not.toBeInTheDocument();

    finish("Test.Alpha");
    expect(calls("upgrade")).toEqual(["Test.Alpha"]);
  });

  it("names a queued package in its message, not its id", async () => {
    await open("Updates");
    await updateAll();
    finish("Test.Alpha");
    finish("Test.Bravo");
    expect(screen.getByText("Bravo updated")).toBeInTheDocument();
  });

  it("drops finished rows at once but reloads the lists only when the queue is empty", async () => {
    await open("Updates");
    await updateAll();
    const loads = calls("list_upgradable").length;

    vi.useFakeTimers();
    try {
      finish("Test.Alpha");
      expect(screen.queryByText("Alpha")).not.toBeInTheDocument();
      act(() => vi.advanceTimersByTime(2000));
      finish("Test.Bravo");
      act(() => vi.advanceTimersByTime(2000));
      expect(calls("list_upgradable")).toHaveLength(loads);

      // Even if the last one fails, the earlier successes still need a reload.
      finish("Test.Charlie", { ok: false, error: { kind: "HashMismatch" } });
      act(() => vi.advanceTimersByTime(2000));
      expect(calls("list_upgradable")).toHaveLength(loads + 1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("does not show a cancelled operation as an error", async () => {
    await open("Updates");
    await userEvent.click(row("Alpha").getByRole("button", { name: "Update" }));
    await userEvent.click(row("Alpha").getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(calls("cancel")).toEqual(["Test.Alpha"]));

    finish("Test.Alpha", { ok: false, error: { kind: "Cancelled" } });
    expect(screen.getByText("Operation cancelled")).toBeInTheDocument();
    expect(screen.queryByText("The operation was cancelled.")).not.toBeInTheDocument();
  });

  it("reports an operation that never started and moves on", async () => {
    const backend = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation((cmd, args) =>
      cmd === "upgrade" && (args as { id: string }).id === "Test.Alpha"
        ? Promise.reject({ kind: "InvalidId", detail: "nope" })
        : backend(cmd, args),
    );
    await open("Updates");
    await updateAll();
    expect(await screen.findByText(/identifier is not valid/)).toBeInTheDocument();
    await waitFor(() => expect(calls("upgrade")).toEqual(["Test.Alpha", "Test.Bravo"]));
  });

  it("forgets the leftover scan of an uninstall cancelled while waiting", async () => {
    await open("Installed");
    for (const name of ["Alpha", "Bravo"]) {
      await userEvent.click(row(name).getByRole("button", { name: "Uninstall" }));
      const dialog = await screen.findByRole("dialog");
      await userEvent.click(within(dialog).getByRole("button", { name: "Uninstall" }));
    }
    await userEvent.click(row("Bravo").getByRole("button", { name: "Cancel" }));
    finish("Test.Alpha", { action: "uninstall" });
    await waitFor(() => expect(calls("scan_leftovers")).toEqual(["Test.Alpha"]));

    // Removed again later, this time without asking for the scan.
    await userEvent.click(row("Bravo").getByRole("button", { name: "Uninstall" }));
    const dialog = await screen.findByRole("dialog");
    await userEvent.click(within(dialog).getByRole("checkbox"));
    await userEvent.click(within(dialog).getByRole("button", { name: "Uninstall" }));
    finish("Test.Bravo", { action: "uninstall" });
    expect(calls("uninstall")).toEqual(["Test.Alpha", "Test.Bravo"]);
    expect(calls("scan_leftovers")).toEqual(["Test.Alpha"]);
  });

  it("lets a removal replace a waiting update, but not a running one", async () => {
    await open("Updates");
    await updateAll(); // Alpha runs, Bravo and Charlie wait.
    await goTo("Installed");
    for (const name of ["Alpha", "Bravo"]) {
      await userEvent.click(screen.getByRole("checkbox", { name: `Select ${name}` }));
    }
    await userEvent.click(screen.getByRole("button", { name: "Uninstall selected" }));
    await confirm("Uninstall");

    expect(
      screen.getByText("Alpha already has an operation running or waiting."),
    ).toBeInTheDocument();
    expect(screen.getByText("1 selected")).toBeInTheDocument();

    finish("Test.Alpha");
    finish("Test.Charlie");
    expect(calls("upgrade")).toEqual(["Test.Alpha", "Test.Charlie"]);
    expect(calls("uninstall")).toEqual(["Test.Bravo"]);

    // Nothing left to update once it is gone, even before the lists reload.
    finish("Test.Bravo", { action: "uninstall" });
    await goTo("Updates");
    expect(screen.queryByText("Bravo")).not.toBeInTheDocument();
  });

  it("looks for leftovers under the installed name, not the catalogue's", async () => {
    answer("search", [pkg("Alpha", { name: "Alpha for Windows" })]);
    render(<App />);
    await userEvent.type(
      screen.getByRole("searchbox", { name: /search packages/i }),
      "alpha",
    );
    await screen.findByText("Alpha for Windows", undefined, { timeout: 2000 });

    await goTo("Installed");
    await userEvent.click(await screen.findByRole("checkbox", { name: "Select Alpha" }));
    await userEvent.click(screen.getByRole("button", { name: "Uninstall selected" }));
    await confirm("Uninstall");
    expect(invokeMock).toHaveBeenCalledWith("prepare_cleanup", {
      id: "Test.Alpha",
      name: "Alpha",
    });
  });

  it("applies each outcome to every list while the queue is still busy", async () => {
    answer("search", [pkg("Newcomer", { available: null })]);
    await open("Installed");

    // Removed: gone from the updates as well, and no longer selected.
    await userEvent.click(screen.getByRole("checkbox", { name: "Select Alpha" }));
    await userEvent.click(row("Alpha").getByRole("button", { name: "Uninstall" }));
    await userEvent.click(
      within(await screen.findByRole("dialog")).getByRole("checkbox"),
    );
    await confirm("Uninstall");
    await userEvent.click(row("Bravo").getByRole("button", { name: "Uninstall" }));
    await confirm("Uninstall");
    finish("Test.Alpha", { action: "uninstall" });
    expect(screen.queryByText("1 selected")).not.toBeInTheDocument();
    await goTo("Updates");
    await screen.findByText("Charlie");

    // Installed: not offered again while Charlie is still being updated.
    await goTo("Discover");
    await userEvent.type(
      screen.getByRole("searchbox", { name: /search packages/i }),
      "new",
    );
    await screen.findByText("Newcomer", undefined, { timeout: 2000 });
    await userEvent.click(row("Newcomer").getByRole("button", { name: "Install" }));
    await goTo("Updates");
    await userEvent.click(row("Charlie").getByRole("button", { name: "Update" }));
    finish("Test.Bravo", { action: "uninstall" });
    finish("Test.Newcomer", { action: "install" });
    await goTo("Discover");
    expect(row("Newcomer").getByRole("button", { name: "Installed" })).toBeDisabled();

    // Not in the Installed list yet: removing it from there would look for
    // leftovers under the catalogue name.
    await goTo("Installed");
    expect(screen.queryByText("Newcomer")).not.toBeInTheDocument();
  });

  it("shows a running import, lets it be stopped, and reloads even if it fails", async () => {
    await open("Installed");
    await userEvent.click(screen.getByRole("button", { name: "Import list" }));
    await confirm("Import list");
    expect(screen.getByText("Importing a list…")).toBeInTheDocument();

    const loads = calls("list_installed").length;
    await userEvent.click(screen.getByRole("button", { name: "Stop importing" }));
    expect(calls("cancel")).toEqual(["*"]);
    finish("*", { action: "import", ok: false, error: { kind: "Cancelled" } });
    await waitFor(() => expect(calls("list_installed").length).toBeGreaterThan(loads), {
      timeout: 2000,
    });
    expect(screen.queryByText("Importing a list…")).not.toBeInTheDocument();
  });

  it("says so when Windows does not let an installer be stopped", async () => {
    answer("cancel", false);
    await open("Updates");
    await updateAll();
    await userEvent.click(row("Alpha").getByRole("button", { name: "Cancel" }));
    expect(await screen.findByText(/did not let Wingman stop Alpha/)).toBeInTheDocument();
    // It is still running, so nothing else may start.
    expect(calls("upgrade")).toEqual(["Test.Alpha"]);
  });

  it("warns that restarting as administrator interrupts what is running", async () => {
    await open("Updates");
    await updateAll();
    finish("Test.Alpha", { ok: false, error: { kind: "NeedsElevation" } });
    const dialog = within(await screen.findByRole("dialog"));
    expect(dialog.getByText(/Still running: Bravo/)).toBeInTheDocument();

    finish("Test.Bravo");
    finish("Test.Charlie");
    expect(dialog.queryByText(/Still running/)).not.toBeInTheDocument();
  });

  it("still notifies about updates when the check had to wait for the queue", async () => {
    vi.useFakeTimers();
    try {
      render(<App />);
      await act(() => vi.advanceTimersByTimeAsync(100));
      fireEvent.click(screen.getAllByRole("button", { name: "Install" })[0]);
      const [id] = calls("install");

      // The start-up check comes due while the install is running.
      await act(() => vi.advanceTimersByTimeAsync(6000));
      expect(calls("list_upgradable")).toEqual([]);

      finish(id!, { action: "install" });
      await act(() => vi.advanceTimersByTimeAsync(1000));
      expect(calls("list_upgradable")).toHaveLength(1);
      await vi.waitFor(() => expect(sendNotification).toHaveBeenCalledTimes(1));
    } finally {
      vi.useRealTimers();
    }
  });

  it("redraws only the row that made progress", async () => {
    await open("Updates");
    await updateAll();
    iconRender.mockClear();

    progress("Test.Alpha", 10);
    progress("Test.Alpha", 20);
    expect(iconRender.mock.calls.flat()).toEqual(["Test.Alpha", "Test.Alpha"]);
  });
});
