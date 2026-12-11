import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { CopilotSignInRecord } from "../../../daemon/types";
import type { ModelCatalog, ModelChoice, ModelProvider, SurfaceResult } from "../../../sources/surfaces/types";
import type { SurfaceState } from "../../services";
import { CHOICE_PREFERENCE_KEY } from "./modelChoice";
import { ModelPicker } from "./ModelPicker";

const observed = { observedAt: "2026-11-15T10:00:00Z", ageMs: 0 };
const provenance = { kind: "daemon", id: "D14" } as const;

function provider(id: string, name: string): ModelProvider {
  return {
    id,
    name,
    installed: true,
    launchable: true,
    modelSelection: "supported",
    models: { status: "ok", value: [{ id: "m1", label: "Model one" }], ...observed },
    efforts: { status: "ok", value: ["low", "high"], ...observed },
    modes: { status: "unsupported", reason: "Chat modes are not used here." },
  };
}

function catalog(providers: ModelProvider[]): SurfaceResult<{ providers: ModelProvider[] }> {
  return { status: "ok", data: { providers }, provenance, ...observed };
}

/** Copilot with no model or effort list to choose from, as when its model list could not be read. Its listed shape is in modelCatalogLive.test.ts. */
function copilot(overrides: Partial<ModelProvider> = {}): ModelProvider {
  return {
    id: "github-copilot",
    name: "GitHub Copilot",
    installed: true,
    launchable: true,
    modelSelection: "unsupported",
    models: { status: "unsupported", reason: "The Copilot model list could not be read." },
    efforts: { status: "unsupported", reason: "Reasoning effort is not offered for GitHub Copilot." },
    modes: { status: "unsupported", reason: "Chat modes are not used here." },
    ...overrides,
  };
}

function signIn(state: CopilotSignInRecord["state"], reason: string | null = null): CopilotSignInRecord {
  return { state, reason, checked_at_ms: 1, premium_requests: null, ai_credits: null, warning: null };
}

/** The copilotSignIn source the picker reads: the free status read answers `record`, and a check is never run here. */
function copilotSource(record: CopilotSignInRecord) {
  return {
    checkCopilotSignIn: vi.fn(async () => ({ status: "ok", data: record, provenance, ...observed }) as SurfaceResult<CopilotSignInRecord>),
    copilotSignInStatus: vi.fn(async () => ({ status: "ok", data: record, provenance, ...observed }) as SurfaceResult<CopilotSignInRecord>),
  };
}

describe("ModelPicker in a live chat", () => {
  it("lists a launchable Copilot as choosable, never as the default, and a launchable Codex stays the default", async () => {
    const user = userEvent.setup();
    const pi = provider("pi", "Pi");
    render(
      <ModelPicker
        catalog={catalog([copilot(), { ...pi, launchable: false, detail: "the daemon cannot launch pi" }, provider("codex", "Codex")])}
        provenance={provenance}
      />,
    );
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    const select = screen.getByRole("combobox", { name: "Harness" });
    expect(within(select).getByRole("option", { name: "GitHub Copilot" })).toBeEnabled();
    expect(within(select).queryByRole("option", { name: /^Pi/ })).toBeNull();
    expect(within(select).getByRole("option", { name: "Codex" })).toBeEnabled();
    expect(select).toHaveValue("codex");
    expect(screen.getByText("Pi: the daemon cannot launch pi")).toBeInTheDocument();
  });

  it("sends the Copilot choice with the message, and says once that a message uses the user's Copilot seat", async () => {
    const user = userEvent.setup();
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    render(
      <ModelPicker
        catalog={catalog([copilot()])}
        provenance={provenance}
        copilotSignIn={copilotSource(signIn("ready"))}
        onChoiceChange={onChoiceChange}
      />,
    );
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    expect(screen.queryByText(/premium requests or AI credits/)).not.toBeInTheDocument();
    const select = screen.getByRole("combobox", { name: "Harness" });
    expect(select).toHaveValue("");
    await user.selectOptions(select, "github-copilot");
    await waitFor(() => expect(onChoiceChange).toHaveBeenLastCalledWith({ agent: "github-copilot" }));
    expect(screen.getByText("A Copilot message uses premium requests or AI credits on your Copilot seat.")).toBeInTheDocument();
    expect(screen.queryByRole("combobox", { name: "Model" })).toBeDisabled();
  });

  it("lists Copilot as not signed in, with the daemon's fix, and does not let it be chosen", async () => {
    const user = userEvent.setup();
    render(
      <ModelPicker
        catalog={catalog([provider("codex", "Codex"), copilot()])}
        provenance={provenance}
        copilotSignIn={copilotSource(signIn("not_signed_in", "Not signed in to GitHub Copilot. Run `copilot login`, then retry."))}
      />,
    );
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    const select = await screen.findByRole("combobox", { name: "Harness" });
    await waitFor(() => expect(within(select).getByRole("option", { name: "GitHub Copilot (not signed in)" })).toBeDisabled());
    expect(screen.getByText(/GitHub Copilot: Not signed in to GitHub Copilot/)).toBeInTheDocument();
    expect(select).toHaveValue("codex");
  });

  it("lists Copilot on an account with no seat, and shows the daemon's reason", async () => {
    const user = userEvent.setup();
    render(
      <ModelPicker
        catalog={catalog([provider("codex", "Codex"), copilot()])}
        provenance={provenance}
        copilotSignIn={copilotSource(signIn("no_seat", "This GitHub account has no GitHub Copilot subscription."))}
      />,
    );
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    const select = await screen.findByRole("combobox", { name: "Harness" });
    await waitFor(() => expect(within(select).getByRole("option", { name: "GitHub Copilot (no Copilot seat)" })).toBeDisabled());
    expect(screen.getByText(/This GitHub account has no GitHub Copilot subscription/)).toBeInTheDocument();
  });

  it("keeps Copilot choosable while sign-in is not confirmed, and says so", async () => {
    const user = userEvent.setup();
    render(
      <ModelPicker
        catalog={catalog([provider("codex", "Codex"), copilot()])}
        provenance={provenance}
        copilotSignIn={copilotSource(signIn("not_checked", "Not confirmed yet: sign-in is checked on your first Copilot use."))}
      />,
    );
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    const select = await screen.findByRole("combobox", { name: "Harness" });
    await waitFor(() => expect(screen.getByText(/GitHub Copilot: Not confirmed yet/)).toBeInTheDocument());
    expect(within(select).getByRole("option", { name: "GitHub Copilot" })).toBeEnabled();
  });

  it("shows Copilot's own reason when its CLI is missing, instead of a blanket not-available message", async () => {
    const user = userEvent.setup();
    render(
      <ModelPicker
        catalog={catalog([provider("codex", "Codex"), copilot({ launchable: false, detail: "the copilot executable was not found" })])}
        provenance={provenance}
      />,
    );
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    const select = screen.getByRole("combobox", { name: "Harness" });
    expect(within(select).getByRole("option", { name: "GitHub Copilot (not launchable)" })).toBeDisabled();
    expect(screen.getByText("GitHub Copilot: the copilot executable was not found")).toBeInTheDocument();
    expect(screen.queryByText(/not available for chat/)).not.toBeInTheDocument();
  });

  it("reports nothing until the user changes a part of the choice, then the displayed choice", async () => {
    const user = userEvent.setup();
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    render(
      <ModelPicker
        catalog={catalog([provider("codex", "Codex"), provider("claude-code", "Claude Code")])}
        provenance={provenance}
        onChoiceChange={onChoiceChange}
      />,
    );
    expect(onChoiceChange).toHaveBeenLastCalledWith(null);
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    await user.selectOptions(screen.getByRole("combobox", { name: "Harness" }), "claude-code");
    // The agent alone: the model and effort the picker shows as defaults are not part of the choice.
    await waitFor(() => expect(onChoiceChange).toHaveBeenLastCalledWith({ agent: "claude-code" }));
    await user.selectOptions(screen.getByRole("combobox", { name: "Model" }), "m1");
    await waitFor(() => expect(onChoiceChange).toHaveBeenLastCalledWith({ agent: "claude-code", model: "m1" }));
    const effort = screen.getByRole("combobox", { name: "Effort" });
    await waitFor(() => expect(effort).toBeEnabled());
    await user.selectOptions(effort, "high");
    await waitFor(() =>
      expect(onChoiceChange).toHaveBeenLastCalledWith({ agent: "claude-code", model: "m1", effort: "high" }),
    );
  });
});

describe("ModelPicker saved choice (DPES-1105)", () => {
  const savedValue = (): unknown => JSON.parse(window.localStorage.getItem(CHOICE_PREFERENCE_KEY) ?? "null");
  const save = (value: ModelChoice) => window.localStorage.setItem(CHOICE_PREFERENCE_KEY, JSON.stringify(value));
  const fixture = { kind: "fixture", id: "D14", fixture: "model-catalog" } as const;

  it("restores the saved choice on mount, before any default, and sends it as the user's own choice", () => {
    save({ agent: "claude-code", model: "m1", effort: "high" });
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    render(
      <ModelPicker
        catalog={catalog([provider("codex", "Codex"), provider("claude-code", "Claude Code")])}
        provenance={provenance}
        onChoiceChange={onChoiceChange}
      />,
    );
    expect(screen.getByRole("button", { name: "Model settings: Claude Code · Model one · high" })).toBeInTheDocument();
    expect(onChoiceChange).toHaveBeenLastCalledWith({ agent: "claude-code", model: "m1", effort: "high" });
  });

  it("saves each change, and saves nothing until the user changes a part", async () => {
    const user = userEvent.setup();
    render(<ModelPicker catalog={catalog([provider("codex", "Codex"), provider("claude-code", "Claude Code")])} provenance={provenance} />);
    expect(window.localStorage.getItem(CHOICE_PREFERENCE_KEY)).toBeNull();
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    await user.selectOptions(screen.getByRole("combobox", { name: "Harness" }), "claude-code");
    expect(savedValue()).toEqual({ agent: "claude-code" });
    await user.selectOptions(screen.getByRole("combobox", { name: "Model" }), "m1");
    expect(savedValue()).toEqual({ agent: "claude-code", model: "m1" });
    await user.selectOptions(screen.getByRole("combobox", { name: "Effort" }), "high");
    expect(savedValue()).toEqual({ agent: "claude-code", model: "m1", effort: "high" });
  });

  it("keeps a saved provider the daemon cannot launch, shows its reason, and sends no choice", async () => {
    const user = userEvent.setup();
    save({ agent: "claude-code", model: "m1" });
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    const unlaunchable = { ...provider("claude-code", "Claude Code"), launchable: false, detail: "the claude executable was not found" };
    render(
      <ModelPicker catalog={catalog([provider("codex", "Codex"), unlaunchable])} provenance={provenance} onChoiceChange={onChoiceChange} />,
    );
    expect(screen.getByRole("button", { name: "Model settings: Claude Code · unavailable" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    expect(screen.getByRole("combobox", { name: "Harness" })).toHaveValue("claude-code");
    expect(screen.getByText(/Your choice is unavailable\. The claude executable was not found\./)).toBeInTheDocument();
    expect(onChoiceChange).toHaveBeenLastCalledWith(null);
    expect(savedValue()).toEqual({ agent: "claude-code", model: "m1" });
  });

  it("keeps a saved model the daemon's catalog no longer lists, and sends no choice", () => {
    save({ agent: "codex", model: "gone" });
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    render(<ModelPicker catalog={catalog([provider("codex", "Codex")])} provenance={provenance} onChoiceChange={onChoiceChange} />);
    expect(screen.getByRole("button", { name: "Model settings: Codex · unavailable" })).toBeInTheDocument();
    expect(screen.getByText(/Your choice is unavailable\. The daemon's catalog does not list model gone\./)).toBeInTheDocument();
    expect(onChoiceChange).toHaveBeenLastCalledWith(null);
  });

  it("sends a saved provider-only choice even when that provider's model list is never read", () => {
    save({ agent: "codex" });
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    const unread: ModelProvider = { ...provider("codex", "Codex"), models: { status: "unknown", reason: "not read yet" } };
    render(<ModelPicker catalog={catalog([unread])} provenance={provenance} onChoiceChange={onChoiceChange} />);
    expect(onChoiceChange).toHaveBeenLastCalledWith({ agent: "codex" });
  });

  it("keeps a saved provider the catalog no longer lists, and does not show the default in its place", async () => {
    const user = userEvent.setup();
    save({ agent: "pi" });
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    render(<ModelPicker catalog={catalog([provider("codex", "Codex")])} provenance={provenance} onChoiceChange={onChoiceChange} />);
    expect(screen.getByRole("button", { name: "Model settings: pi · unavailable" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    expect(screen.getByRole("combobox", { name: "Harness" })).toHaveValue("pi");
    expect(screen.getByRole("option", { name: "pi (saved)" })).toBeDisabled();
    expect(onChoiceChange).toHaveBeenLastCalledWith(null);
  });

  it("shows a saved choice as not confirmed while the catalog loads, then sends it once the catalog confirms it", () => {
    save({ agent: "codex", model: "m1" });
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    const loading: SurfaceState<ModelCatalog> = { status: "loading" };
    const { rerender } = render(<ModelPicker catalog={loading} provenance={provenance} onChoiceChange={onChoiceChange} />);
    expect(screen.getByRole("button", { name: "Model settings: codex · not confirmed" })).toBeInTheDocument();
    expect(onChoiceChange).toHaveBeenLastCalledWith(null);
    rerender(<ModelPicker catalog={catalog([provider("codex", "Codex")])} provenance={provenance} onChoiceChange={onChoiceChange} />);
    expect(screen.getByRole("button", { name: "Model settings: Codex · Model one · default effort" })).toBeInTheDocument();
    expect(onChoiceChange).toHaveBeenLastCalledWith({ agent: "codex", model: "m1" });
  });

  it("keeps a saved Copilot choice when the account is signed out, shows the daemon's reason, and sends no choice", async () => {
    save({ agent: "github-copilot" });
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    const source = copilotSource(signIn("not_signed_in", "Run copilot login, then try again."));
    render(
      <ModelPicker
        catalog={catalog([provider("codex", "Codex"), copilot()])}
        provenance={provenance}
        copilotSignIn={source}
        onChoiceChange={onChoiceChange}
      />,
    );
    expect(await screen.findByRole("button", { name: "Model settings: GitHub Copilot · unavailable" })).toBeInTheDocument();
    expect(screen.getByText(/Your choice is unavailable\. Run copilot login, then try again\./)).toBeInTheDocument();
    // The sign-in answer arrives on its own tick; the picker then reports no choice.
    await waitFor(() => expect(onChoiceChange).toHaveBeenLastCalledWith(null));
    expect(source.copilotSignInStatus).toHaveBeenCalled();
  });

  it("on a daemon that cannot take a model choice, reports the saved choice so a send is blocked, and keeps it", async () => {
    const user = userEvent.setup();
    save({ agent: "codex", model: "m1" });
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    render(
      <ModelPicker
        catalog={catalog([provider("codex", "Codex")])}
        provenance={provenance}
        selectionSupported={false}
        onChoiceChange={onChoiceChange}
      />,
    );
    expect(onChoiceChange).toHaveBeenLastCalledWith({ agent: "codex", model: "m1" });
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    expect(screen.getByText(/The connected daemon cannot take a model choice, so a message/)).toBeInTheDocument();
    expect(screen.queryByText(/Your choice is/)).toBeNull();
    expect(savedValue()).toEqual({ agent: "codex", model: "m1" });
  });

  it("still blocks a saved choice on a daemon that cannot take one when the catalog is also unavailable", () => {
    save({ agent: "codex", model: "m1" });
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    const down: SurfaceResult<ModelCatalog> = {
      status: "unavailable",
      reason: "the catalog is not answering",
      provenance,
      ...observed,
    };
    render(
      <ModelPicker catalog={down} provenance={provenance} selectionSupported={false} onChoiceChange={onChoiceChange} />,
    );
    expect(onChoiceChange).toHaveBeenLastCalledWith({ agent: "codex", model: "m1" });
    expect(savedValue()).toEqual({ agent: "codex", model: "m1" });
  });

  it("Use the daemon default removes the saved choice, reports no choice, and shows the daemon default", async () => {
    const user = userEvent.setup();
    save({ agent: "codex", model: "m1" });
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    render(
      <ModelPicker
        catalog={catalog([provider("codex", "Codex")])}
        provenance={provenance}
        selectionSupported={false}
        onChoiceChange={onChoiceChange}
      />,
    );
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    await user.click(screen.getByRole("button", { name: "Use the daemon default" }));
    expect(window.localStorage.getItem(CHOICE_PREFERENCE_KEY)).toBeNull();
    expect(onChoiceChange).toHaveBeenLastCalledWith(null);
    expect(screen.getByRole("button", { name: "Model settings: Codex · default model · default effort" })).toBeInTheDocument();
    expect(screen.queryByText(/The connected daemon cannot take a model choice/)).toBeNull();
  });

  it("offers Use the daemon default only while a choice is made", async () => {
    const user = userEvent.setup();
    render(<ModelPicker catalog={catalog([provider("codex", "Codex")])} provenance={provenance} />);
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    expect(screen.queryByRole("button", { name: "Use the daemon default" })).toBeNull();
  });

  it("neither restores nor saves the choice in fixture mode, so the live store is never changed", async () => {
    const user = userEvent.setup();
    save({ agent: "claude-code" });
    const setItem = vi.spyOn(Storage.prototype, "setItem");
    try {
      const fixtureCatalog: SurfaceResult<{ providers: ModelProvider[] }> = {
        status: "ok",
        data: { providers: [provider("codex", "Codex"), provider("claude-code", "Claude Code")] },
        provenance: fixture,
        ...observed,
      };
      const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
      render(<ModelPicker catalog={fixtureCatalog} provenance={fixture} onChoiceChange={onChoiceChange} />);
      expect(screen.getByRole("button", { name: /^Model settings: Codex/ })).toBeInTheDocument();
      await user.click(screen.getByRole("button", { name: /^Model settings/ }));
      await user.selectOptions(screen.getByRole("combobox", { name: "Harness" }), "claude-code");
      expect(setItem).not.toHaveBeenCalledWith(CHOICE_PREFERENCE_KEY, expect.anything());
      expect(savedValue()).toEqual({ agent: "claude-code" });
      expect(onChoiceChange.mock.calls.every(([choice]) => choice === null)).toBe(true);
    } finally {
      setItem.mockRestore();
    }
  });

  it("lists fixture providers in catalog order, since fixture ids are not the table's", async () => {
    const user = userEvent.setup();
    const fixture = { kind: "fixture", id: "D14", fixture: "model-catalog" } as const;
    const fixtureCatalog: SurfaceResult<{ providers: ModelProvider[] }> = {
      status: "ok",
      data: { providers: [provider("fixture:provider-codex", "Codex"), provider("fixture:provider-claude", "Claude Code")] },
      provenance: fixture,
      ...observed,
    };
    render(<ModelPicker catalog={fixtureCatalog} provenance={fixture} />);
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    const select = screen.getByRole("combobox", { name: "Harness" });
    expect(within(select).getAllByRole("option").map((option) => option.textContent)).toEqual(["Codex", "Claude Code"]);
  });

  it("starts at the default, and keeps the picker working, when browser storage is blocked", async () => {
    const user = userEvent.setup();
    const blocked = () => {
      throw new DOMException("storage is blocked", "SecurityError");
    };
    const getItem = vi.spyOn(Storage.prototype, "getItem").mockImplementation(blocked);
    const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation(blocked);
    try {
      const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
      render(
        <ModelPicker
          catalog={catalog([provider("codex", "Codex"), provider("claude-code", "Claude Code")])}
          provenance={provenance}
          onChoiceChange={onChoiceChange}
        />,
      );
      expect(screen.getByRole("button", { name: "Model settings: Codex · default model · default effort" })).toBeInTheDocument();
      await user.click(screen.getByRole("button", { name: /^Model settings/ }));
      await user.selectOptions(screen.getByRole("combobox", { name: "Harness" }), "claude-code");
      expect(onChoiceChange).toHaveBeenLastCalledWith({ agent: "claude-code" });
    } finally {
      getItem.mockRestore();
      setItem.mockRestore();
    }
  });
});

describe("ModelPicker and OMP (DPES-1234)", () => {
  const save = (value: ModelChoice) => window.localStorage.setItem(CHOICE_PREFERENCE_KEY, JSON.stringify(value));
  /** OMP's models are `provider/model` ids, and each model lists its own efforts. `openai` is not one of the three table providers, so its model is never listed. */
  const omp = (): ModelProvider => ({
    ...provider("omp", "OMP"),
    models: {
      status: "ok",
      value: [
        { id: "anthropic/claude-sonnet", label: "Claude Sonnet", efforts: ["low", "high"], defaultEffort: "low" },
        { id: "openai-codex/gpt-x", label: "GPT X", efforts: ["medium"], defaultEffort: null },
        { id: "openai/gpt-x", label: "GPT API", efforts: ["medium"], defaultEffort: null },
      ],
      ...observed,
    },
    efforts: { status: "unsupported", reason: "efforts are per model" },
  });

  it("lists the harnesses in the table's order, and the default stays the first launchable legacy row", async () => {
    const user = userEvent.setup();
    render(
      <ModelPicker
        catalog={catalog([provider("codex", "Codex"), provider("claude-code", "Claude Code"), copilot(), omp()])}
        provenance={provenance}
      />,
    );
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    const select = screen.getByRole("combobox", { name: "Harness" });
    expect(within(select).getAllByRole("option").map((option) => option.textContent)).toEqual([
      "OMP",
      "Claude Code",
      "Codex",
      "GitHub Copilot",
    ]);
    expect(select).toHaveValue("codex");
    expect(screen.getByRole("button", { name: /^Model settings: Codex/ })).toBeInTheDocument();
  });

  it("lists only the chosen provider's OMP models, and each model's own efforts", async () => {
    const user = userEvent.setup();
    render(<ModelPicker catalog={catalog([provider("codex", "Codex"), omp()])} provenance={provenance} />);
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    await user.selectOptions(screen.getByRole("combobox", { name: "Harness" }), "omp");
    const model = screen.getByRole("combobox", { name: "Model" });
    expect(within(model).getByRole("option", { name: "Claude Sonnet" })).toHaveAttribute("value", "anthropic/claude-sonnet");
    expect(within(model).queryByRole("option", { name: "GPT X" })).toBeNull();
    await user.selectOptions(model, "anthropic/claude-sonnet");
    const effort = screen.getByRole("combobox", { name: "Effort" });
    await waitFor(() => expect(effort).toBeEnabled());
    expect(within(effort).getAllByRole("option").map((option) => option.textContent)).toEqual(["Default effort", "low", "high"]);
    await user.selectOptions(screen.getByRole("combobox", { name: "Provider" }), "codex");
    expect(model).toHaveValue("openai-codex/gpt-x");
    expect(within(model).getAllByRole("option").map((option) => option.textContent)).toEqual(["Default model", "GPT X"]);
    expect(within(effort).getAllByRole("option").map((option) => option.textContent)).toEqual(["Default effort", "medium"]);
  });

  it("restores a saved OMP choice on mount, and reports it as the choice a message is sent with", () => {
    save({ agent: "omp", model: "anthropic/claude-sonnet", effort: "high" });
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    render(<ModelPicker catalog={catalog([provider("codex", "Codex"), omp()])} provenance={provenance} onChoiceChange={onChoiceChange} />);
    expect(screen.getByRole("button", { name: "Model settings: OMP · Claude Sonnet · high" })).toBeInTheDocument();
    expect(onChoiceChange).toHaveBeenLastCalledWith({ agent: "omp", model: "anthropic/claude-sonnet", effort: "high" });
  });

  it("shows a saved OMP choice the catalog no longer lists as unavailable, and sends no choice", () => {
    save({ agent: "omp", model: "anthropic/claude-sonnet" });
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    render(<ModelPicker catalog={catalog([provider("codex", "Codex")])} provenance={provenance} onChoiceChange={onChoiceChange} />);
    expect(screen.getByRole("button", { name: "Model settings: omp · unavailable" })).toBeInTheDocument();
    expect(onChoiceChange).toHaveBeenLastCalledWith(null);
  });

  it("does not show OMP as the default when Codex, Claude Code and Copilot cannot launch, and an explicit pick is honored", async () => {
    const user = userEvent.setup();
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    const codex = { ...provider("codex", "Codex"), launchable: false, detail: "the codex executable was not found" };
    const claude = { ...provider("claude-code", "Claude Code"), launchable: false, detail: "the claude executable was not found" };
    render(
      <ModelPicker
        catalog={catalog([codex, claude, copilot({ launchable: false, detail: "the copilot executable was not found" }), omp()])}
        provenance={provenance}
        onChoiceChange={onChoiceChange}
      />,
    );
    expect(onChoiceChange).toHaveBeenLastCalledWith(null);
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    const select = screen.getByRole("combobox", { name: "Harness" });
    expect(select).toHaveValue("");
    expect(within(select).getByRole("option", { name: "Codex (not launchable)" })).toBeDisabled();
    expect(within(select).getByRole("option", { name: "OMP" })).toBeEnabled();
    expect(screen.getByRole("button", { name: /^Model settings/ })).not.toHaveAccessibleName(/OMP/);
    await user.selectOptions(select, "omp");
    await waitFor(() => expect(onChoiceChange).toHaveBeenLastCalledWith({ agent: "omp" }));
    expect(select).toHaveValue("omp");
  });

  it("defaults the OMP Provider to the first provider with models, and choosing another pins its first model", async () => {
    const user = userEvent.setup();
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    render(<ModelPicker catalog={catalog([provider("codex", "Codex"), omp()])} provenance={provenance} onChoiceChange={onChoiceChange} />);
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    await user.selectOptions(screen.getByRole("combobox", { name: "Harness" }), "omp");
    const providerSelect = screen.getByRole("combobox", { name: "Provider" });
    expect(providerSelect).toBeEnabled();
    expect(providerSelect).toHaveValue("claude-code");
    const model = screen.getByRole("combobox", { name: "Model" });
    expect(within(model).getAllByRole("option").map((option) => option.textContent)).toEqual(["Default model", "Claude Sonnet"]);
    await user.selectOptions(providerSelect, "codex");
    expect(providerSelect).toHaveValue("codex");
    expect(within(model).getAllByRole("option").map((option) => option.textContent)).toEqual(["Default model", "GPT X"]);
    await waitFor(() => expect(onChoiceChange).toHaveBeenLastCalledWith({ agent: "omp", model: "openai-codex/gpt-x" }));
  });

  it("shows a native harness as its own disabled Provider", async () => {
    const user = userEvent.setup();
    render(<ModelPicker catalog={catalog([provider("codex", "Codex"), provider("claude-code", "Claude Code")])} provenance={provenance} />);
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    await user.selectOptions(screen.getByRole("combobox", { name: "Harness" }), "claude-code");
    const providerSelect = screen.getByRole("combobox", { name: "Provider" });
    expect(providerSelect).toBeDisabled();
    expect(providerSelect).toHaveDisplayValue("Claude Code");
  });

  it("never offers OMP as a Provider", async () => {
    const user = userEvent.setup();
    render(<ModelPicker catalog={catalog([provider("codex", "Codex"), omp()])} provenance={provenance} />);
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    await user.selectOptions(screen.getByRole("combobox", { name: "Harness" }), "omp");
    const providerSelect = screen.getByRole("combobox", { name: "Provider" });
    expect(within(providerSelect).getAllByRole("option").map((option) => option.textContent)).toEqual([
      "Claude Code",
      "Codex",
      "GitHub Copilot",
    ]);
  });

  it("marks a Provider not signed in only when OMP's sign-in record for it says so", async () => {
    const user = userEvent.setup();
    const checkSignIn = vi.fn().mockResolvedValue({
      providers: [
        { id: "anthropic", name: "Anthropic", available: true, authenticated: true },
        { id: "github-copilot", name: "GitHub Copilot", available: true, authenticated: false },
      ],
    });
    render(
      <ModelPicker
        catalog={catalog([provider("codex", "Codex"), omp()])}
        provenance={provenance}
        ompSignIn={{ checkSignIn, loginProvider: vi.fn() }}
      />,
    );
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    await user.selectOptions(screen.getByRole("combobox", { name: "Harness" }), "omp");
    const providerSelect = screen.getByRole("combobox", { name: "Provider" });
    await waitFor(() =>
      expect(within(providerSelect).getAllByRole("option").map((option) => option.textContent)).toEqual([
        "Claude Code",
        "Codex",
        "GitHub Copilot (not signed in)",
      ]),
    );
  });

  it("notes that OMP answers with its own default model while no model is chosen", async () => {
    const user = userEvent.setup();
    save({ agent: "omp" });
    render(<ModelPicker catalog={catalog([provider("codex", "Codex"), omp()])} provenance={provenance} />);
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    expect(screen.getByRole("combobox", { name: "Provider" })).toHaveValue("claude-code");
    expect(
      screen.getByText("No model is chosen, so OMP answers with its default model, which may not be a Claude Code model."),
    ).toBeInTheDocument();
  });

  it("notes which provider a saved model belongs to when the shown Provider is another", async () => {
    const user = userEvent.setup();
    save({ agent: "omp", model: "openrouter/x" });
    const routed: ModelProvider = {
      ...omp(),
      models: { status: "ok", value: [{ id: "openrouter/x", label: "Router X" }], ...observed },
    };
    render(<ModelPicker catalog={catalog([provider("codex", "Codex"), routed])} provenance={provenance} />);
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    expect(screen.getByRole("combobox", { name: "Provider" })).toHaveValue("claude-code");
    expect(
      screen.getByText("Messages use openrouter/x, which is not a Claude Code model, until you choose one here."),
    ).toBeInTheDocument();
  });

  it("keeps the pinned model when a Provider with no models is chosen, and notes the mismatch", async () => {
    const user = userEvent.setup();
    save({ agent: "omp", model: "anthropic/claude-sonnet" });
    const checkSignIn = vi.fn().mockResolvedValue({
      providers: [{ id: "github-copilot", name: "GitHub Copilot", available: true, authenticated: false }],
    });
    render(
      <ModelPicker
        catalog={catalog([provider("codex", "Codex"), omp()])}
        provenance={provenance}
        ompSignIn={{ checkSignIn, loginProvider: vi.fn() }}
      />,
    );
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    await user.selectOptions(screen.getByRole("combobox", { name: "Provider" }), "github-copilot");
    expect(screen.getByRole("combobox", { name: "Provider" })).toHaveValue("github-copilot");
    expect(screen.getByRole("combobox", { name: "Model" })).toHaveValue("anthropic/claude-sonnet");
    expect(await screen.findByText("GitHub Copilot: not signed in")).toBeInTheDocument();
    expect(
      screen.getByText("Messages use anthropic/claude-sonnet, which is not a GitHub Copilot model, until you choose one here."),
    ).toBeInTheDocument();
  });

  it("shows the Copilot billing note when OMP runs the GitHub Copilot Provider", async () => {
    const user = userEvent.setup();
    render(<ModelPicker catalog={catalog([provider("codex", "Codex"), omp()])} provenance={provenance} />);
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    await user.selectOptions(screen.getByRole("combobox", { name: "Harness" }), "omp");
    expect(screen.queryByText(/premium requests or AI credits/)).toBeNull();
    await user.selectOptions(screen.getByRole("combobox", { name: "Provider" }), "github-copilot");
    expect(
      screen.getByText("A Copilot message uses premium requests or AI credits on your Copilot seat."),
    ).toBeInTheDocument();
  });

  it("lists in the OMP sign-in panel only the login provider of the chosen Provider", async () => {
    const user = userEvent.setup();
    const checkSignIn = vi.fn().mockResolvedValue({
      providers: [
        { id: "anthropic", name: "Anthropic", available: true, authenticated: false },
        { id: "openai-codex", name: "OpenAI Codex", available: true, authenticated: false },
      ],
    });
    render(
      <ModelPicker
        catalog={catalog([provider("codex", "Codex"), omp()])}
        provenance={provenance}
        ompSignIn={{ checkSignIn, loginProvider: vi.fn() }}
      />,
    );
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    await user.selectOptions(screen.getByRole("combobox", { name: "Harness" }), "omp");
    expect(await screen.findByText("Anthropic: not signed in")).toBeInTheDocument();
    expect(screen.queryByText(/OpenAI Codex/)).toBeNull();
    await user.selectOptions(screen.getByRole("combobox", { name: "Provider" }), "codex");
    expect(await screen.findByText("OpenAI Codex: not signed in")).toBeInTheDocument();
    expect(screen.queryByText(/Anthropic/)).toBeNull();
  });

  it("keeps a saved OMP model from a provider the picker does not list visible as saved, and sends it", async () => {
    const user = userEvent.setup();
    save({ agent: "omp", model: "openai/gpt-x" });
    const onChoiceChange = vi.fn<(choice: ModelChoice | null) => void>();
    render(<ModelPicker catalog={catalog([provider("codex", "Codex"), omp()])} provenance={provenance} onChoiceChange={onChoiceChange} />);
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    expect(screen.getByRole("combobox", { name: "Provider" })).toHaveValue("claude-code");
    const model = screen.getByRole("combobox", { name: "Model" });
    expect(model).toHaveValue("openai/gpt-x");
    expect(within(model).getByRole("option", { name: "openai/gpt-x (saved)" })).toBeDisabled();
    expect(within(model).queryByRole("option", { name: "GPT API" })).toBeNull();
    expect(onChoiceChange).toHaveBeenLastCalledWith({ agent: "omp", model: "openai/gpt-x" });
  });
});

describe("ModelPicker and chat modes", () => {
  it("disables a provider whose compatibility fails for the mode it runs with, and offers a retry", async () => {
    const user = userEvent.setup();
    const onRetry = vi.fn();
    const copilotWithReadFailure = {
      ...copilot(),
      modeCompatibility: { plan: { retryable: true, reason: "Could not confirm CLI compatibility. Retry the check." } },
    };
    const picker = (modeIds: string[]) => (
      <ModelPicker
        catalog={catalog([provider("codex", "Codex"), copilotWithReadFailure])}
        provenance={provenance}
        modeIdsFor={() => modeIds}
        onRetry={onRetry}
      />
    );
    const { rerender } = render(picker(["plan"]));
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    expect(screen.getByRole("option", { name: "GitHub Copilot (compatibility not confirmed)" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Retry compatibility check" }));
    expect(onRetry).toHaveBeenCalledOnce();
    rerender(picker(["standard"]));
    expect(within(screen.getByRole("combobox", { name: "Harness" })).getByRole("option", { name: "GitHub Copilot" })).toBeEnabled();
    expect(screen.queryByRole("button", { name: "Retry compatibility check" })).not.toBeInTheDocument();
  });

  it("retry now is pending while the catalog is read again, then says the list was checked", async () => {
    const user = userEvent.setup();
    const onRetry = vi.fn();
    const unread: ModelProvider = { ...provider("codex", "Codex"), models: { status: "unknown", reason: "not read yet" } };
    const view = (refreshing: boolean, providers: ModelProvider[]) => (
      <ModelPicker catalog={catalog(providers)} provenance={provenance} onRetry={onRetry} refreshing={refreshing} />
    );
    const { rerender } = render(view(false, [unread]));
    await user.click(screen.getByRole("button", { name: /Model settings/ }));
    await user.click(screen.getByRole("button", { name: "Retry now" }));
    expect(onRetry).toHaveBeenCalledOnce();
    rerender(view(true, [unread]));
    expect(screen.getByRole("button", { name: "Retry now" })).toHaveAttribute("aria-busy", "true");
    expect(screen.getByText("Checking the model list again…")).toHaveAttribute("role", "status");
    rerender(view(false, [provider("codex", "Codex")]));
    expect(screen.getByText("The model list was checked again.")).toHaveAttribute("role", "status");
  });

  it("a failed catalog read is an alert, not a status line", async () => {
    const user = userEvent.setup();
    const failed = { status: "unavailable", reason: "the daemon did not answer", provenance, ...observed } as SurfaceResult<ModelCatalog>;
    render(<ModelPicker catalog={failed} provenance={provenance} onRetry={vi.fn()} />);
    await user.click(screen.getByRole("button", { name: /Model settings/ }));
    expect(screen.getByRole("alert")).toHaveTextContent("Model settings are not available: the daemon did not answer");
  });

  it("offers Retry now when the catalog read fails", async () => {
    const user = userEvent.setup();
    const onRetry = vi.fn();
    const failed = { status: "unavailable", reason: "the daemon closed the connection", provenance, ...observed } as SurfaceResult<ModelCatalog>;
    render(<ModelPicker catalog={failed} provenance={provenance} onRetry={onRetry} />);
    await user.click(screen.getByRole("button", { name: /Model settings/ }));
    await user.click(screen.getByRole("button", { name: "Retry now" }));
    expect(onRetry).toHaveBeenCalledOnce();
  });

  it("reads the model and effort in the chip as chosen or default, with the full words in the accessible name", async () => {
    const user = userEvent.setup();
    render(<ModelPicker catalog={catalog([provider("codex", "Codex")])} provenance={provenance} />);
    const chip = () => screen.getByRole("button", { name: /^Model settings/ });
    // Both default: one word covers both.
    expect(chip()).toHaveTextContent("Codex · default");
    expect(chip()).toHaveAccessibleName("Model settings: Codex · default model · default effort");
    await user.click(chip());
    // The default model with a chosen effort: "default" names the model, and the effort is the one chosen.
    await user.selectOptions(screen.getByRole("combobox", { name: "Effort" }), "high");
    await waitFor(() => expect(chip()).toHaveTextContent("Codex · default · high"));
    expect(chip()).toHaveAccessibleName("Model settings: Codex · default model · high");
    // A chosen model keeps its label. Choosing a model clears the effort, so the default effort shows its words.
    await user.selectOptions(screen.getByRole("combobox", { name: "Model" }), "m1");
    await waitFor(() => expect(chip()).toHaveTextContent("Codex · Model one · default effort"));
    expect(chip()).toHaveAccessibleName("Model settings: Codex · Model one · default effort");
    // Both chosen.
    await user.selectOptions(screen.getByRole("combobox", { name: "Effort" }), "high");
    await waitFor(() => expect(chip()).toHaveTextContent("Codex · Model one · high"));
    expect(chip()).toHaveAccessibleName("Model settings: Codex · Model one · high");
  });

  it("shows a fixture agent without its placeholder qualifier, and keeps the qualifier in the accessible name", () => {
    const fixture = { kind: "fixture", id: "D14", fixture: "model-catalog" } as const;
    const fixtureCatalog: SurfaceResult<{ providers: ModelProvider[] }> = {
      status: "ok",
      data: { providers: [provider("codex", "Codex (placeholder)")] },
      provenance: fixture,
      ...observed,
    };
    render(<ModelPicker catalog={fixtureCatalog} provenance={fixture} />);
    const chip = screen.getByRole("button", { name: /^Model settings/ });
    expect(within(chip).getByText("Codex · default · high")).toBeInTheDocument();
    expect(within(chip).getByText("PLACEHOLDER (D14)")).toBeInTheDocument();
    expect(chip).toHaveAccessibleName("Model settings: Codex (placeholder) · default model · high PLACEHOLDER (D14)");
  });

  it("mounts ProviderSignInCheck for OMP and refreshes the model catalog after authentication", async () => {
    const user = userEvent.setup();
    const onRetry = vi.fn();
    const checkSignIn = vi
      .fn()
      .mockResolvedValueOnce({ providers: [{ id: "anthropic", name: "Anthropic", available: true, authenticated: false }] })
      .mockResolvedValueOnce({ providers: [{ id: "anthropic", name: "Anthropic", available: true, authenticated: true }] });
    const loginProvider = vi.fn().mockResolvedValue({ provider: "anthropic", state: "authenticated" });
    render(
      <ModelPicker
        catalog={catalog([provider("omp", "OMP")])}
        provenance={provenance}
        ompSignIn={{ checkSignIn, loginProvider }}
        onRetry={onRetry}
      />,
    );
    await user.click(screen.getByRole("button", { name: /^Model settings/ }));
    await user.selectOptions(screen.getByRole("combobox", { name: "Harness" }), "omp");
    expect(await screen.findByText(/Anthropic: not signed in/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await waitFor(() => {
      expect(loginProvider).toHaveBeenCalledWith("anthropic");
      expect(onRetry).toHaveBeenCalled();
    });
    expect(await screen.findByText(/Anthropic: signed in/)).toBeInTheDocument();
  });

  it("treats a pending capability probe as checking and auto-retries even when models are ok", async () => {
    vi.useFakeTimers();
    try {
      const onRetry = vi.fn();
      const pendingOmp: ModelProvider = {
        ...provider("omp", "OMP"),
        installed: false,
        launchable: false,
        probePending: true,
      };
      render(
        <ModelPicker
          catalog={catalog([pendingOmp, provider("codex", "Codex")])}
          provenance={provenance}
          onRetry={onRetry}
        />,
      );
      vi.advanceTimersByTime(2000);
      expect(onRetry).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("waits for an in-flight refresh to finish before scheduling the next pending-probe retry", () => {
    vi.useFakeTimers();
    try {
      const onRetry = vi.fn();
      const pendingOmp: ModelProvider = {
        ...provider("omp", "OMP"),
        installed: false,
        launchable: false,
        probePending: true,
      };
      const { rerender } = render(
        <ModelPicker
          catalog={catalog([pendingOmp, provider("codex", "Codex")])}
          provenance={provenance}
          refreshing={true}
          onRetry={onRetry}
        />,
      );
      vi.advanceTimersByTime(4000);
      expect(onRetry).not.toHaveBeenCalled();

      rerender(
        <ModelPicker
          catalog={catalog([pendingOmp, provider("codex", "Codex")])}
          provenance={provenance}
          refreshing={false}
          onRetry={onRetry}
        />,
      );
      vi.advanceTimersByTime(2000);
      expect(onRetry).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("validates a saved OMP model once its pending capability probe settles to launchable", async () => {
    const user = userEvent.setup();
    const validate = vi.fn(async () => ({ status: "ok" as const, data: { valid: true as const }, provenance, ...observed }));
    const pendingOmp: ModelProvider = {
      ...provider("omp", "OMP"),
      installed: false,
      launchable: false,
      probePending: true,
    };
    const readyOmp = provider("omp", "OMP");
    localStorage.setItem(CHOICE_PREFERENCE_KEY, JSON.stringify({ agent: "omp", model: "m1" }));
    try {
      const { rerender } = render(
        <ModelPicker
          catalog={catalog([pendingOmp, provider("codex", "Codex")])}
          provenance={provenance}
          validate={validate}
        />,
      );
      await user.click(screen.getByRole("button", { name: /^Model settings/ }));
      expect(validate).not.toHaveBeenCalled();

      rerender(
        <ModelPicker
          catalog={catalog([readyOmp, provider("codex", "Codex")])}
          provenance={provenance}
          validate={validate}
        />,
      );
      await waitFor(() => expect(validate).toHaveBeenCalledWith("omp", { model: "m1" }));
    } finally {
      localStorage.removeItem(CHOICE_PREFERENCE_KEY);
    }
  });
});
