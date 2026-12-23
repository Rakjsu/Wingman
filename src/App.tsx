import { Suspense, lazy, useCallback, useEffect, useMemo, useRef, useState } from "react";
import "./App.css";
import { CleanupDialog, type CleanupRequest } from "./components/CleanupDialog";
import { ConfirmDialog, type ConfirmRequest } from "./components/ConfirmDialog";
import {
  EmptyState,
  ErrorBanner,
  SkeletonGrid,
  SkeletonList,
} from "./components/Feedback";
import { FeaturedGrid } from "./components/FeaturedGrid";
import {
  IconDownload,
  IconRefresh,
  IconSearch,
  IconUpload,
  IconX,
} from "./components/Icons";
import { LogPanel, type LogLine } from "./components/LogPanel";
import { Modal } from "./components/Modal";
import { Onboarding } from "./components/Onboarding";
import { PackageList } from "./components/PackageList";
import type { RowAction } from "./components/PackageRow";
import { ShortcutsDialog } from "./components/ShortcutsDialog";
import { Sidebar, type Section } from "./components/Sidebar";
import { Toasts } from "./components/Toasts";
import { FEATURED, findFeatured } from "./data/featured";
import { useDebounced } from "./hooks/useDebounced";
import { useLocalStorage, useStringSet } from "./hooks/useLocalStorage";
import { useOperationQueue, type QueuedOperation } from "./hooks/useOperationQueue";
import { useTheme } from "./hooks/useTheme";
import { useToasts } from "./hooks/useToasts";
import { useWingetEvents } from "./hooks/useWingetEvents";
import { compareStrings, currentLang, setLang, t, type Lang, type TKey } from "./i18n";
import { api } from "./lib/api";
import {
  errorMessage,
  isCancellation,
  needsElevation,
  toWingetError,
} from "./lib/errors";
import type {
  DoneEvent,
  HistoryEntry,
  OperationAction,
  Package,
  ProgressEvent,
  SortKey,
  StartupInfo,
  WingetError,
} from "./lib/types";

// Neither is needed to paint the first screen.
const PackageDetailsDrawer = lazy(() =>
  import("./components/PackageDetailsDrawer").then((m) => ({
    default: m.PackageDetailsDrawer,
  })),
);
const HistoryList = lazy(() =>
  import("./components/HistoryList").then((m) => ({ default: m.HistoryList })),
);

type LoadState = "idle" | "loading" | "error";
interface BusyEntry {
  percent: number | null;
  name: string;
}

const DONE_TOAST = {
  install: "toast.installed",
  uninstall: "toast.uninstalled",
  upgrade: "toast.upgraded",
  import: "toast.imported",
} as const satisfies Record<OperationAction, TKey>;

const MAX_LOG_LINES = 800;
const UPDATE_POLL_MS = 6 * 60 * 60 * 1000;

export default function App() {
  const { preference, setPreference } = useTheme();
  const { toasts, push, dismiss } = useToasts();

  const [lang, setLangState] = useState<Lang>(() => currentLang());
  const [startup, setStartup] = useState<StartupInfo | null>(null);
  const [startupChecking, setStartupChecking] = useState(true);

  const [section, setSection] = useLocalStorage<Section>("wingman.section", "discover");
  const [query, setQuery] = useState("");
  const debouncedQuery = useDebounced(query, 400);
  const [sourceFilter, setSourceFilter] = useLocalStorage<string>("wingman.source", "");

  const [searchResults, setSearchResults] = useState<Package[]>([]);
  const [searchState, setSearchState] = useState<LoadState>("idle");

  const [installed, setInstalled] = useState<Package[]>([]);
  // Installed since that list was last read. Kept apart because all that is known
  // is the catalogue name, and removing an app needs the name Windows has.
  const [justInstalled, setJustInstalled] = useState<Set<string>>(new Set());
  const [installedState, setInstalledState] = useState<LoadState>("loading");
  const [installedFilter, setInstalledFilter] = useState("");
  const [sortKey, setSortKey] = useLocalStorage<SortKey>("wingman.sort", "name");
  const [sortDesc, setSortDesc] = useLocalStorage("wingman.sortDesc", false);

  const [upgradable, setUpgradable] = useState<Package[]>([]);
  const [upgradableState, setUpgradableState] = useState<LoadState>("loading");
  const [upgradesLoaded, setUpgradesLoaded] = useState(false);

  const [busy, setBusy] = useState<Record<string, BusyEntry>>({});
  const [logLines, setLogLines] = useState<LogLine[]>([]);
  const [logOpen, setLogOpen] = useLocalStorage("wingman.logOpen", false);
  const [error, setError] = useState<WingetError | null>(null);
  const [confirm, setConfirm] = useState<ConfirmRequest | null>(null);
  const [details, setDetails] = useState<Package | null>(null);
  const [elevation, setElevation] = useState(false);
  const [shortcuts, setShortcuts] = useState(false);
  const [selection, setSelection] = useState<Set<string>>(new Set());
  // One dialog per cleaned package, shown in arrival order.
  const [cleanupQueue, setCleanupQueue] = useState<CleanupRequest[]>([]);

  const favorites = useStringSet("wingman.favorites");
  const pins = useStringSet("wingman.pins");
  const [history, setHistory] = useLocalStorage<HistoryEntry[]>("wingman.history", []);

  const searchRef = useRef<HTMLInputElement>(null);
  const logId = useRef(0);
  const lastUpdateCount = useRef(0);
  // A background update check was put off and still owes its notification.
  const notifyDue = useRef(false);
  const refreshTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  // An operation changed what is installed and the lists do not show it yet.
  const refreshDue = useRef(false);
  // Package ids whose uninstall should be followed by a leftover scan.
  const deepCleanIntents = useRef(new Set<string>());

  // -- data loading ---------------------------------------------------------

  const loadInstalled = useCallback(async () => {
    setInstalledState("loading");
    try {
      setInstalled(await api.listInstalled());
      setJustInstalled(new Set());
      setInstalledState("idle");
    } catch (e) {
      setError(toWingetError(e));
      setInstalledState("error");
    }
  }, []);

  const loadUpgradable = useCallback(async () => {
    setUpgradableState("loading");
    try {
      const list = await api.listUpgradable();
      setUpgradable(list);
      setUpgradableState("idle");
      setUpgradesLoaded(true);
      return list;
    } catch (e) {
      setError(toWingetError(e));
      setUpgradableState("error");
      return [];
    }
  }, []);

  useEffect(
    () => () => {
      if (refreshTimer.current) clearTimeout(refreshTimer.current);
    },
    [],
  );

  const checkStartup = useCallback(async () => {
    setStartupChecking(true);
    try {
      const info = await api.checkWinget();
      setStartup(info);
      if (!info.error) void loadInstalled();
    } catch (e) {
      setStartup({
        error: toWingetError(e),
        backend: "Cli",
        winget_version: null,
        app_version: "",
        log_dir: "",
      });
    } finally {
      setStartupChecking(false);
    }
  }, [loadInstalled]);

  useEffect(() => {
    void checkStartup();
  }, [checkStartup]);

  // Upgrades are the slowest query, so only pay for it when the tab is opened.
  useEffect(() => {
    if (section === "updates" && !upgradesLoaded && !startup?.error) {
      void loadUpgradable();
    }
  }, [section, upgradesLoaded, startup, loadUpgradable]);

  // -- operation queue ------------------------------------------------------

  const {
    enqueue,
    complete,
    remove: unqueue,
    clear: clearQueue,
    isIdle,
    pending,
  } = useOperationQueue(
    useCallback((op) => {
      setBusy((prev) => ({ ...prev, [op.id]: { percent: null, name: op.name } }));
    }, []),
  );

  const notifyIfNeeded = useCallback(async (count: number) => {
    if (count === 0 || count === lastUpdateCount.current) return;
    lastUpdateCount.current = count;
    try {
      const { isPermissionGranted, requestPermission, sendNotification } =
        await import("@tauri-apps/plugin-notification");
      let granted = await isPermissionGranted();
      if (!granted) granted = (await requestPermission()) === "granted";
      if (granted) {
        sendNotification({
          title: t("app.title"),
          body: t("toast.updatesAvailable", { n: count }),
        });
      }
    } catch (e) {
      console.warn("wingman: notification unavailable", e);
    }
  }, []);

  /**
   * Reload both lists once the queue has emptied. Reloading in between would
   * swap the list for a skeleton, hiding the progress and the cancel buttons of
   * whatever is still running.
   */
  const refreshWhenIdle = useCallback(() => {
    if (!refreshDue.current || !isIdle()) return;
    if (refreshTimer.current) clearTimeout(refreshTimer.current);
    refreshTimer.current = setTimeout(() => {
      refreshTimer.current = null;
      // Something else started meanwhile; its completion will bring us back.
      if (!isIdle()) return;
      refreshDue.current = false;
      void loadInstalled();
      const notify = notifyDue.current;
      notifyDue.current = false;
      void loadUpgradable().then((list) => {
        if (notify) void notifyIfNeeded(list.length);
      });
    }, 800);
  }, [isIdle, loadInstalled, loadUpgradable, notifyIfNeeded]);

  const finishBusy = useCallback(
    (id: string) => {
      setBusy((prev) => {
        if (!(id in prev)) return prev;
        const next = { ...prev };
        delete next[id];
        return next;
      });
      complete(id);
      refreshWhenIdle();
    },
    [complete, refreshWhenIdle],
  );

  // -- events ---------------------------------------------------------------

  const appendLog = useCallback((text: string, isError: boolean) => {
    setLogLines((prev) => {
      const next = [...prev, { id: logId.current++, text, isError }];
      return next.length > MAX_LOG_LINES ? next.slice(-MAX_LOG_LINES) : next;
    });
  }, []);

  const onProgress = useCallback(
    (event: ProgressEvent) => {
      if (event.line) appendLog(`[${event.action}] ${event.line}`, event.is_stderr);
      if (event.percent !== null && event.percent !== undefined) {
        setBusy((prev) => {
          const entry = prev[event.id];
          if (!entry) return prev;
          return { ...prev, [event.id]: { ...entry, percent: event.percent } };
        });
      }
    },
    [appendLog],
  );

  const onDone = useCallback(
    (event: DoneEvent) => {
      const name = busy[event.id]?.name || findFeatured(event.id)?.name || event.id;
      // An import that fails may still have installed most of its list.
      if (event.ok || event.action === "import") refreshDue.current = true;
      if (event.ok) {
        // The full reload waits for the queue, so apply the outcome now:
        // otherwise the package would keep offering what was just done to it.
        const others = (prev: Package[]) => prev.filter((p) => p.id !== event.id);
        if (event.action === "upgrade" || event.action === "uninstall") {
          setUpgradable(others);
        }
        if (event.action === "uninstall") {
          setInstalled(others);
          setSelection((prev) => {
            if (!prev.has(event.id)) return prev;
            const next = new Set(prev);
            next.delete(event.id);
            return next;
          });
        }
        if (event.action === "install" || event.action === "uninstall") {
          setJustInstalled((prev) => {
            const next = new Set(prev);
            if (event.action === "install") next.add(event.id);
            else next.delete(event.id);
            return next;
          });
        }
      }
      finishBusy(event.id);

      setHistory((prev) =>
        [
          {
            id: event.id,
            action: event.action,
            ok: event.ok,
            at: Date.now(),
            errorKind: event.error?.kind,
          },
          ...prev,
        ].slice(0, 200),
      );

      if (event.ok) {
        push(t(DONE_TOAST[event.action], { name }), "success");
        if (event.action === "import") push(t("import.skipped"), "info");
        if (event.action === "uninstall" && deepCleanIntents.current.has(event.id)) {
          deepCleanIntents.current.delete(event.id);
          void api
            .scanLeftovers(event.id)
            .then((scan) => {
              if (scan.items.length > 0) {
                setCleanupQueue((queue) => [
                  ...queue,
                  {
                    packageId: event.id,
                    packageName: name,
                    items: scan.items,
                    elevated: scan.elevated,
                  },
                ]);
              } else {
                push(t("cleanup.none", { name }), "info");
              }
            })
            .catch((e) => setError(toWingetError(e)));
        }
      } else if (event.error) {
        deepCleanIntents.current.delete(event.id);
        if (isCancellation(event.error)) {
          push(t("toast.cancelled"), "info");
        } else if (needsElevation(event.error)) {
          setElevation(true);
        } else {
          setError(event.error);
        }
      }
    },
    [busy, finishBusy, push, setHistory],
  );

  useWingetEvents(onProgress, onDone);

  // -- search ---------------------------------------------------------------

  useEffect(() => {
    const q = debouncedQuery.trim();
    if (q.length < 2) {
      setSearchResults([]);
      setSearchState("idle");
      return;
    }
    let cancelled = false;
    setSearchState("loading");
    api
      .search(q, sourceFilter || undefined)
      .then((results) => {
        if (cancelled) return;
        setSearchResults(results);
        setSearchState("idle");
      })
      .catch((e) => {
        if (cancelled) return;
        setError(toWingetError(e));
        setSearchState("error");
      });
    return () => {
      cancelled = true;
    };
  }, [debouncedQuery, sourceFilter]);

  // -- background update check ---------------------------------------------

  useEffect(() => {
    if (startup?.error) return;

    const check = () => {
      if (!isIdle()) {
        // Same reason as `refreshWhenIdle`, which picks this up later.
        refreshDue.current = true;
        notifyDue.current = true;
        return;
      }
      void loadUpgradable().then((list) => void notifyIfNeeded(list.length));
    };

    // Check once at startup rather than making the user wait a whole interval.
    const first = setTimeout(check, 4000);
    const timer = setInterval(check, UPDATE_POLL_MS);

    return () => {
      clearTimeout(first);
      clearInterval(timer);
    };
  }, [loadUpgradable, startup, isIdle, notifyIfNeeded]);

  // -- shortcuts ------------------------------------------------------------

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement | null;
      const typing =
        target?.tagName === "INPUT" ||
        target?.tagName === "TEXTAREA" ||
        target?.isContentEditable;
      const ctrl = event.ctrlKey || event.metaKey;

      if (ctrl && (event.key.toLowerCase() === "f" || event.key.toLowerCase() === "k")) {
        event.preventDefault();
        setSection("discover");
        setTimeout(() => searchRef.current?.focus(), 0);
      } else if (ctrl && ["1", "2", "3", "4"].includes(event.key)) {
        event.preventDefault();
        setSection(
          (
            { "1": "discover", "2": "installed", "3": "updates", "4": "history" } as const
          )[event.key as "1" | "2" | "3" | "4"],
        );
      } else if (event.key === "?" && !typing) {
        event.preventDefault();
        setShortcuts(true);
      } else if (event.key === "Escape") {
        setError(null);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [setSection]);

  // -- derived --------------------------------------------------------------

  const installedIds = useMemo(
    () => new Set([...installed.map((p) => p.id), ...justInstalled]),
    [installed, justInstalled],
  );
  const busyIds = useMemo(() => new Set(Object.keys(busy)), [busy]);
  const queuedIds = useMemo(() => new Set(pending), [pending]);

  // What "Update all" would start right now.
  const upgradeTargets = useMemo(
    () =>
      upgradable.filter(
        (p) =>
          !pins.set.has(p.id) &&
          !p.requires_explicit_upgrade &&
          !busyIds.has(p.id) &&
          !queuedIds.has(p.id),
      ),
    [upgradable, pins.set, busyIds, queuedIds],
  );
  const upgradesUnderway = upgradable.some(
    (p) => busyIds.has(p.id) || queuedIds.has(p.id),
  );

  const visibleInstalled = useMemo(() => {
    const needle = installedFilter.trim().toLowerCase();
    const filtered = needle
      ? installed.filter(
          (p) =>
            p.name.toLowerCase().includes(needle) || p.id.toLowerCase().includes(needle),
        )
      : installed;

    const sorted = [...filtered].sort((a, b) => {
      if (sortKey === "id") return compareStrings(a.id, b.id);
      if (sortKey === "source")
        return (
          compareStrings(a.source ?? "", b.source ?? "") ||
          compareStrings(a.name || a.id, b.name || b.id)
        );
      return compareStrings(a.name || a.id, b.name || b.id);
    });
    return sortDesc ? sorted.reverse() : sorted;
  }, [installed, installedFilter, sortKey, sortDesc]);

  const favoriteEntries = useMemo(
    () => FEATURED.filter((p) => favorites.set.has(p.id)),
    [favorites.set],
  );

  const rowState = useCallback(
    (pkg: Package) => ({
      busy: busyIds.has(pkg.id),
      queued: queuedIds.has(pkg.id),
      percent: busy[pkg.id]?.percent ?? null,
      installed: installedIds.has(pkg.id),
      favorite: favorites.set.has(pkg.id),
      pinned: pins.set.has(pkg.id),
      selected: selection.has(pkg.id),
    }),
    [busy, busyIds, queuedIds, installedIds, favorites.set, pins.set, selection],
  );

  // -- actions --------------------------------------------------------------

  const operation = useCallback(
    (action: RowAction, pkg: Package, version?: string): QueuedOperation => ({
      id: pkg.id,
      action,
      name: pkg.name || pkg.id,
      run: () =>
        (action === "install"
          ? api.install(pkg.id, version)
          : action === "uninstall"
            ? api.uninstall(pkg.id)
            : api.upgrade(pkg.id)
        ).catch((e) => {
          // It never started, so no `winget-done` will come to report this.
          setError(toWingetError(e));
          finishBusy(pkg.id);
        }),
    }),
    [finishBusy],
  );

  const enqueueAction = useCallback(
    (action: RowAction, pkg: Package, version?: string) => {
      setError(null);
      if (enqueue(operation(action, pkg, version)).length > 0) {
        push(t("toast.alreadyQueued", { name: pkg.name || pkg.id }), "info");
      }
    },
    [enqueue, operation, push],
  );

  /// The ARP snapshot must exist before the uninstaller erases the registry
  /// entry, so this runs at confirm time, not after the uninstall.
  const armDeepClean = useCallback((pkg: Package) => {
    deepCleanIntents.current.add(pkg.id);
    void api
      .prepareCleanup(pkg.id, pkg.name || pkg.id)
      .catch((e) => console.warn("wingman: cleanup snapshot failed", e));
  }, []);

  const handleAction = useCallback(
    (action: RowAction, pkg: Package) => {
      if (action === "uninstall") {
        setConfirm({
          title: t("confirm.uninstall.title", { name: pkg.name || pkg.id }),
          body: t("confirm.uninstall.body"),
          confirmLabel: t("action.uninstall"),
          destructive: true,
          checkbox: { label: t("cleanup.option"), defaultChecked: true },
          onConfirm: (deepClean) => {
            if (deepClean) armDeepClean(pkg);
            else deepCleanIntents.current.delete(pkg.id);
            enqueueAction("uninstall", pkg);
          },
        });
        return;
      }
      enqueueAction(action, pkg);
    },
    [enqueueAction, armDeepClean],
  );

  // Search rows for something already installed offer to remove it instead.
  const handleSearchAction = useCallback(
    (action: RowAction, pkg: Package) =>
      handleAction(installedIds.has(pkg.id) ? "uninstall" : action, pkg),
    [handleAction, installedIds],
  );

  // Read through a ref so a progress tick does not give every row a new handler.
  const busyRef = useRef(busy);
  busyRef.current = busy;

  const stopRunning = useCallback(
    (id: string) => {
      void api.cancel(id).then((stopped) => {
        if (stopped) finishBusy(id);
        else if (busyRef.current[id]) {
          push(t("toast.cancelFailed", { name: busyRef.current[id].name }), "error");
        }
      });
    },
    [finishBusy, push],
  );

  const handleCancel = useCallback(
    (pkg: Package) => {
      if (unqueue(pkg.id)) {
        deepCleanIntents.current.delete(pkg.id);
        push(t("toast.cancelled"), "info");
        return;
      }
      const percent = busyRef.current[pkg.id]?.percent ?? 0;
      const stop = () => stopRunning(pkg.id);
      // Losing a nearly-finished install is worth one question.
      if (percent >= 80) {
        setConfirm({
          title: t("confirm.cancel.title", { name: pkg.name || pkg.id }),
          body: t("confirm.cancel.body", { percent }),
          confirmLabel: t("confirm.cancel.action"),
          destructive: true,
          onConfirm: stop,
        });
        return;
      }
      stop();
    },
    [stopRunning, unqueue, push],
  );

  const handleClearQueue = useCallback(() => {
    for (const id of clearQueue()) deepCleanIntents.current.delete(id);
    push(t("toast.cancelled"), "info");
  }, [clearQueue, push]);

  const packageFor = useCallback(
    (id: string): Package => {
      const known =
        searchResults.find((p) => p.id === id) ??
        installed.find((p) => p.id === id) ??
        upgradable.find((p) => p.id === id);
      if (known) return known;
      const featured = findFeatured(id);
      return {
        id,
        name: featured?.name ?? id,
        version: "",
        available: null,
        source: null,
      };
    },
    [searchResults, installed, upgradable],
  );

  const handleInstallById = useCallback(
    (id: string, version?: string) => enqueueAction("install", packageFor(id), version),
    [enqueueAction, packageFor],
  );

  /**
   * One upgrade per listed package instead of `winget upgrade --all`, which
   * knows nothing about pins and would update the skipped packages too.
   */
  const handleUpgradeAll = useCallback(() => {
    if (upgradeTargets.length === 0) return;
    setConfirm({
      title: t("confirm.upgradeAll.title", { n: upgradeTargets.length }),
      body: t("confirm.upgradeAll.body"),
      items: upgradeTargets.map((p) => p.name || p.id),
      confirmLabel: t("updates.upgradeAll"),
      onConfirm: () => {
        setError(null);
        enqueue(upgradeTargets.map((pkg) => operation("upgrade", pkg)));
      },
    });
  }, [upgradeTargets, enqueue, operation]);

  const handleBatchUninstall = useCallback(() => {
    if (selection.size === 0) return;
    // The installed name, not the catalogue's: the leftover scan matches it
    // against what the app registered in Windows, and "Python 3.14" there could
    // be a different Python.
    const targets = [...selection].map(
      (id) => installed.find((p) => p.id === id) ?? packageFor(id),
    );
    setConfirm({
      title: t("confirm.uninstallMany.title", { n: targets.length }),
      body: t("confirm.uninstallMany.body"),
      items: targets.map((p) => p.name || p.id),
      confirmLabel: t("action.uninstall"),
      destructive: true,
      checkbox: { label: t("cleanup.option"), defaultChecked: true },
      onConfirm: (deepClean) => {
        // Nothing can be added for a package while it is being changed, so
        // those stay selected. A waiting update gives way to the removal.
        const running = targets.filter((p) => busyRef.current[p.id]);
        const ready = targets.filter((p) => !busyRef.current[p.id]);
        setSelection(new Set(running.map((p) => p.id)));
        for (const pkg of running) {
          push(t("toast.alreadyQueued", { name: pkg.name || pkg.id }), "info");
        }
        for (const pkg of ready) {
          unqueue(pkg.id);
          if (deepClean) armDeepClean(pkg);
          else deepCleanIntents.current.delete(pkg.id);
        }
        enqueue(ready.map((pkg) => operation("uninstall", pkg)));
      },
    });
  }, [selection, installed, packageFor, enqueue, unqueue, operation, armDeepClean, push]);

  const handleExport = useCallback(async () => {
    try {
      const { save } = await import("@tauri-apps/plugin-dialog");
      const path = await save({
        title: t("installed.export"),
        defaultPath: "wingman-packages.json",
        filters: [{ name: "JSON", extensions: ["json"] }],
      });
      if (!path) return;
      await api.exportList(path);
      push(t("toast.exported"), "success");
    } catch (e) {
      setError(toWingetError(e));
    }
  }, [push]);

  const handleImport = useCallback(async () => {
    try {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const path = await open({
        title: t("installed.import"),
        multiple: false,
        filters: [{ name: "JSON", extensions: ["json"] }],
      });
      if (typeof path !== "string") return;
      setConfirm({
        title: t("confirm.import.title"),
        body: t("confirm.import.body"),
        confirmLabel: t("installed.import"),
        onConfirm: () =>
          enqueue({
            id: "*",
            action: "import",
            name: t("installed.import"),
            run: () =>
              api.importList(path).catch((e) => {
                setError(toWingetError(e));
                finishBusy("*");
              }),
          }),
      });
    } catch (e) {
      setError(toWingetError(e));
    }
  }, [enqueue, finishBusy]);

  const copyId = useCallback(
    (id: string) => {
      navigator.clipboard
        .writeText(id)
        .then(() => push(t("toast.copiedId"), "success"))
        .catch((e) => console.warn("wingman: clipboard unavailable", e));
    },
    [push],
  );

  const openHomepage = useCallback((pkg: Package) => {
    api
      .show(pkg.id)
      .then((d) => (d.homepage ? api.openUrl(d.homepage) : undefined))
      .catch((e) => setError(toWingetError(e)));
  }, []);

  const toggleSelect = useCallback((id: string) => {
    setSelection((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }, []);

  const changeLang = useCallback((next: Lang) => {
    setLang(next);
    setLangState(next);
  }, []);

  // -- render ---------------------------------------------------------------

  if (
    startup?.error &&
    (startup.error.kind === "NotInstalled" || startup.error.kind === "Unsupported")
  ) {
    return (
      <Onboarding
        error={startup.error}
        onRetry={() => void checkStartup()}
        checking={startupChecking}
      />
    );
  }

  const importing = busyIds.has("*");
  const runningName = Object.values(busy)[0]?.name;
  const showFeatured = section === "discover" && debouncedQuery.trim().length < 2;

  const listHandlers = {
    rowState,
    onAction: handleAction,
    onCancel: handleCancel,
    onToggleFavorite: favorites.toggle,
    onDetails: setDetails,
    onCopyId: copyId,
    onOpenHomepage: openHomepage,
  };

  return (
    // Remounting on language change is what makes the switch take effect: `t`
    // is a plain function, so nothing else would re-read the dictionary.
    <div className={`app ${logOpen ? "with-log" : ""}`} key={lang}>
      <a className="skip-link" href="#main">
        {t("a11y.skip")}
      </a>

      <Sidebar
        active={section}
        onChange={setSection}
        updateCount={upgradable.length}
        installedCount={installed.length}
        theme={preference}
        onThemeChange={setPreference}
        onToggleLog={() => setLogOpen((v) => !v)}
        logOpen={logOpen}
        appVersion={startup?.app_version || "0.1.0"}
        lang={lang}
        onLangChange={changeLang}
        onShowShortcuts={() => setShortcuts(true)}
      />

      <main className="content" id="main">
        {error && (
          <ErrorBanner
            message={errorMessage(error)}
            onDismiss={() => setError(null)}
            onRetry={
              section === "installed"
                ? () => void loadInstalled()
                : section === "updates"
                  ? () => void loadUpgradable()
                  : undefined
            }
          />
        )}

        {/* An import belongs to no row, so this is the only sign of it. */}
        {(pending.length > 0 || importing) && (
          <div className="selection-bar" role="group" aria-label={t("queue.waiting")}>
            {importing && (
              <>
                <span>{t("queue.importing")}</span>
                <button
                  type="button"
                  className="btn btn-ghost btn-sm"
                  onClick={() => stopRunning("*")}
                >
                  {t("queue.stopImport")}
                </button>
              </>
            )}
            {pending.length > 0 && (
              <>
                <span>{t("queue.count", { n: pending.length })}</span>
                <button
                  type="button"
                  className="btn btn-ghost btn-sm"
                  onClick={handleClearQueue}
                >
                  {t("queue.clear")}
                </button>
              </>
            )}
          </div>
        )}

        {section === "discover" && (
          <>
            <div className="toolbar toolbar-search">
              <div className="search-wrap">
                <IconSearch className="search-icon" />
                <input
                  ref={searchRef}
                  className="search"
                  type="search"
                  value={query}
                  placeholder={t("search.placeholder")}
                  aria-label={t("search.placeholder")}
                  onChange={(e) => setQuery(e.currentTarget.value)}
                />
                {query && (
                  <button
                    type="button"
                    className="icon-btn search-clear"
                    onClick={() => setQuery("")}
                    title={t("search.clear")}
                  >
                    <IconX />
                    <span className="sr-only">{t("search.clear")}</span>
                  </button>
                )}
              </div>
              <label className="select-wrap">
                <span className="sr-only">{t("source.label")}</span>
                <select
                  value={sourceFilter}
                  onChange={(e) => setSourceFilter(e.currentTarget.value)}
                >
                  <option value="">{t("source.all")}</option>
                  <option value="winget">winget</option>
                  <option value="msstore">msstore</option>
                </select>
              </label>
            </div>

            <p className="status-line" aria-live="polite">
              {searchState === "loading"
                ? t("search.loading")
                : showFeatured
                  ? ""
                  : t("search.results", { n: searchResults.length })}
            </p>

            {showFeatured ? (
              <FeaturedGrid
                installedIds={installedIds}
                busyIds={busyIds}
                favorites={favorites.set}
                favoriteEntries={favoriteEntries}
                onInstall={handleInstallById}
                onToggleFavorite={favorites.toggle}
              />
            ) : searchState === "loading" ? (
              <SkeletonList />
            ) : searchResults.length === 0 ? (
              <EmptyState
                icon="🔍"
                title={t("search.empty", { q: debouncedQuery.trim() })}
              />
            ) : (
              <PackageList
                packages={searchResults}
                action="install"
                {...listHandlers}
                onAction={handleSearchAction}
              />
            )}
          </>
        )}

        {section === "installed" && (
          <>
            <div className="toolbar">
              <div className="search-wrap search-wrap-sm">
                <IconSearch className="search-icon" />
                <input
                  className="search"
                  type="search"
                  value={installedFilter}
                  placeholder={t("installed.filter")}
                  aria-label={t("installed.filter")}
                  onChange={(e) => setInstalledFilter(e.currentTarget.value)}
                />
              </div>
              <label className="select-wrap">
                <span className="sr-only">{t("sort.label")}</span>
                <select
                  value={sortKey}
                  onChange={(e) => setSortKey(e.currentTarget.value as SortKey)}
                >
                  <option value="name">{t("sort.name")}</option>
                  <option value="id">{t("sort.id")}</option>
                  <option value="source">{t("sort.source")}</option>
                </select>
              </label>
              <button
                type="button"
                className="btn btn-ghost"
                aria-pressed={sortDesc}
                title={t("sort.direction")}
                onClick={() => setSortDesc((v) => !v)}
              >
                {sortDesc ? "↓" : "↑"}
                <span className="sr-only">{t("sort.direction")}</span>
              </button>
              <button
                type="button"
                className="btn btn-ghost"
                onClick={() => void loadInstalled()}
              >
                <IconRefresh /> {t("installed.refresh")}
              </button>
              <button
                type="button"
                className="btn btn-ghost"
                onClick={() => void handleExport()}
              >
                <IconDownload /> {t("installed.export")}
              </button>
              <button
                type="button"
                className="btn btn-ghost"
                onClick={() => void handleImport()}
              >
                <IconUpload /> {t("installed.import")}
              </button>
              <span className="counter" aria-live="polite">
                {t("installed.count", { n: installed.length })}
              </span>
            </div>

            {selection.size > 0 && (
              <div className="selection-bar" role="region" aria-live="polite">
                <span>{t("installed.selected", { n: selection.size })}</span>
                <button
                  type="button"
                  className="btn btn-uninstall-solid btn-sm"
                  onClick={handleBatchUninstall}
                >
                  {t("installed.uninstallSelected")}
                </button>
                <button
                  type="button"
                  className="btn btn-ghost btn-sm"
                  onClick={() => setSelection(new Set())}
                >
                  {t("installed.clearSelection")}
                </button>
              </div>
            )}

            {installedState === "loading" ? (
              <SkeletonList />
            ) : visibleInstalled.length === 0 ? (
              <EmptyState icon="📦" title={t("installed.empty")} />
            ) : (
              <PackageList
                packages={visibleInstalled}
                action="uninstall"
                selectable
                onToggleSelect={toggleSelect}
                {...listHandlers}
              />
            )}
          </>
        )}

        {section === "updates" && (
          <>
            <div className="toolbar">
              <button
                type="button"
                className="btn btn-ghost"
                onClick={() => void loadUpgradable()}
              >
                <IconRefresh /> {t("updates.refresh")}
              </button>
              <button
                type="button"
                className="btn btn-primary"
                onClick={handleUpgradeAll}
                disabled={upgradeTargets.length === 0}
              >
                {upgradesUnderway && upgradeTargets.length === 0
                  ? t("updates.upgradingAll")
                  : t("updates.upgradeAll")}
              </button>
              <span className="counter" aria-live="polite">
                {t("updates.count", { n: upgradable.length })}
              </span>
            </div>

            {upgradableState === "loading" ? (
              <SkeletonList rows={4} />
            ) : upgradable.length === 0 ? (
              <EmptyState icon="✅" title={t("updates.empty")} />
            ) : (
              <PackageList
                packages={upgradable}
                action="upgrade"
                showPin
                onTogglePin={pins.toggle}
                {...listHandlers}
              />
            )}
          </>
        )}

        {section === "history" && (
          <Suspense fallback={<SkeletonList rows={4} />}>
            <HistoryList
              entries={history}
              onClear={() => setHistory([])}
              onReinstall={handleInstallById}
            />
          </Suspense>
        )}

        {startupChecking && !startup && <SkeletonGrid />}
      </main>

      {logOpen && (
        <LogPanel
          lines={logLines}
          onClear={() => setLogLines([])}
          onClose={() => setLogOpen(false)}
          onCopied={() => push(t("log.copied"), "success")}
        />
      )}

      <Toasts toasts={toasts} onDismiss={dismiss} />

      {confirm && <ConfirmDialog request={confirm} onClose={() => setConfirm(null)} />}

      {cleanupQueue.length > 0 && !confirm && (
        <CleanupDialog
          key={cleanupQueue[0].packageId}
          request={cleanupQueue[0]}
          onClose={() => setCleanupQueue((queue) => queue.slice(1))}
          onNeedsElevation={() => setElevation(true)}
          onToast={push}
        />
      )}
      {shortcuts && <ShortcutsDialog onClose={() => setShortcuts(false)} />}

      {details && (
        <Suspense fallback={null}>
          <PackageDetailsDrawer
            pkg={details}
            installed={installedIds.has(details.id)}
            onClose={() => setDetails(null)}
            onInstallVersion={handleInstallById}
          />
        </Suspense>
      )}

      {elevation && (
        <Modal
          title={t("elevate.title")}
          onClose={() => setElevation(false)}
          footer={
            <>
              <button
                type="button"
                className="btn btn-ghost"
                onClick={() => setElevation(false)}
              >
                {t("elevate.later")}
              </button>
              <button
                type="button"
                className="btn btn-primary"
                onClick={() => {
                  void api.relaunchElevated().catch((e) => setError(toWingetError(e)));
                  setElevation(false);
                }}
              >
                {t("elevate.action")}
              </button>
            </>
          }
        >
          <p>{t("elevate.body")}</p>
          {runningName && (
            <p role="alert">
              <strong>{t("elevate.interrupts", { name: runningName })}</strong>
            </p>
          )}
        </Modal>
      )}
    </div>
  );
}
