import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Package } from "../lib/types";
import { PackageRow, type RowState } from "./PackageRow";

// Rendered once per row, so counting its calls counts row renders.
const iconRender = vi.hoisted(() => vi.fn());
vi.mock("./PackageIcon", () => ({
  PackageIcon: () => {
    iconRender();
    return null;
  },
}));

const pkg: Package = {
  name: "Visual Studio Code",
  id: "Microsoft.VisualStudioCode",
  version: "1.85.0",
  available: null,
  source: "winget",
};

const idleState: RowState = {
  busy: false,
  queued: false,
  percent: null,
  installed: false,
  favorite: false,
  pinned: false,
};

function setup(overrides: Partial<RowState> = {}, props: Record<string, unknown> = {}) {
  const handlers = {
    onAction: vi.fn(),
    onCancel: vi.fn(),
    onToggleFavorite: vi.fn(),
    onDetails: vi.fn(),
  };
  render(
    <PackageRow
      pkg={pkg}
      action="install"
      state={{ ...idleState, ...overrides }}
      {...handlers}
      {...props}
    />,
  );
  return handlers;
}

describe("PackageRow", () => {
  it("shows the package name, id and version", () => {
    setup();
    expect(screen.getByText("Visual Studio Code")).toBeInTheDocument();
    expect(screen.getByText("Microsoft.VisualStudioCode")).toBeInTheDocument();
    expect(screen.getByText(/1\.85\.0/)).toBeInTheDocument();
  });

  it("triggers the action when the primary button is pressed", async () => {
    const { onAction } = setup();
    await userEvent.click(screen.getByRole("button", { name: /install|instalar/i }));
    expect(onAction).toHaveBeenCalledWith("install", pkg);
  });

  it("disables installing something already installed", () => {
    setup({ installed: true });
    expect(screen.getByRole("button", { name: /installed|instalado/i })).toBeDisabled();
  });

  it("offers cancel and exposes progress while busy", () => {
    const { onCancel } = setup({ busy: true, percent: 42 });
    const bar = screen.getByRole("progressbar");
    expect(bar).toHaveAttribute("aria-valuenow", "42");
    expect(onCancel).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: /cancel|cancelar/i })).toBeInTheDocument();
  });

  it("offers cancel instead of the action while queued", async () => {
    const { onAction, onCancel } = setup({ queued: true });
    expect(screen.getByText("Queued")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Install" })).not.toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(onCancel).toHaveBeenCalledWith(pkg);
    expect(onAction).not.toHaveBeenCalled();
  });

  it("ignores the second half of a double-click, which lands on the other button", () => {
    const { onAction } = setup();
    fireEvent.click(screen.getByRole("button", { name: "Install" }), { detail: 2 });
    expect(onAction).not.toHaveBeenCalled();
    // 1 is an ordinary click, 0 the keyboard.
    fireEvent.click(screen.getByRole("button", { name: "Install" }), { detail: 1 });
    fireEvent.click(screen.getByRole("button", { name: "Install" }), { detail: 0 });
    expect(onAction).toHaveBeenCalledTimes(2);
  });

  it("reflects favorite state to assistive tech", async () => {
    const { onToggleFavorite } = setup({ favorite: true });
    const star = screen.getByRole("button", { name: /favorite|favoritos/i });
    expect(star).toHaveAttribute("aria-pressed", "true");
    await userEvent.click(star);
    expect(onToggleFavorite).toHaveBeenCalledWith(pkg.id);
  });

  it("renders a selection checkbox only when selectable", () => {
    setup({}, { selectable: true, onToggleSelect: vi.fn() });
    expect(screen.getByRole("checkbox")).toBeInTheDocument();
  });

  it("falls back to the id when the name is empty", () => {
    render(
      <PackageRow
        pkg={{ ...pkg, name: "" }}
        action="install"
        state={idleState}
        onAction={vi.fn()}
        onCancel={vi.fn()}
        onToggleFavorite={vi.fn()}
        onDetails={vi.fn()}
      />,
    );
    expect(screen.getAllByText("Microsoft.VisualStudioCode").length).toBeGreaterThan(0);
  });
});

describe("PackageRow memoisation", () => {
  const handlers = {
    onAction: vi.fn(),
    onCancel: vi.fn(),
    onToggleFavorite: vi.fn(),
    onDetails: vi.fn(),
  };
  const row = (state: RowState, props = {}) => (
    <PackageRow pkg={pkg} action="install" state={state} {...handlers} {...props} />
  );

  beforeEach(() => iconRender.mockClear());

  it("does not redraw for a new state object with the same contents", () => {
    const { rerender } = render(row({ ...idleState }));
    rerender(row({ ...idleState }));
    expect(iconRender).toHaveBeenCalledTimes(1);
  });

  it("redraws when any field, or any other prop, changes", () => {
    const { rerender } = render(row({ ...idleState, busy: true, percent: 10 }));
    rerender(row({ ...idleState, busy: true, percent: 11 }));
    expect(iconRender).toHaveBeenCalledTimes(2);
    rerender(row({ ...idleState, busy: true, percent: 11 }, { onDetails: vi.fn() }));
    expect(iconRender).toHaveBeenCalledTimes(3);
    rerender(
      row({ ...idleState, busy: true, percent: 11 }, { pkg: { ...pkg, version: "2" } }),
    );
    expect(iconRender).toHaveBeenCalledTimes(4);
  });
});
