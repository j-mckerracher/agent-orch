import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { ProviderSignInCheck } from "./ProviderSignInCheck";

describe("ProviderSignInCheck (DPES-1234)", () => {
  it("lists provider sign-in states and renders verification URL and code during login", async () => {
    const onRefresh = vi.fn().mockResolvedValue({ providers: [] });
    const onLogin = vi.fn().mockResolvedValue({
      provider: "anthropic",
      state: "pending",
      verification_url: "https://example.test/device",
      user_code: "ABCD-1234",
      detail: "Complete login in your browser.",
    });

    render(
      <ProviderSignInCheck
        providers={[
          { id: "anthropic", name: "Anthropic", available: true, authenticated: false },
          { id: "openai-codex", name: "OpenAI Codex", available: true, authenticated: true },
        ]}
        onRefresh={onRefresh}
        onLogin={onLogin}
      />,
    );

    expect(screen.getByText(/Anthropic: not signed in/)).toBeTruthy();
    expect(screen.getByText(/OpenAI Codex: signed in/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));

    await waitFor(() => {
      expect(onLogin).toHaveBeenCalledWith("anthropic");
      expect(screen.getByText("ABCD-1234")).toBeTruthy();
      expect(screen.getByText("https://example.test/device")).toBeTruthy();
    });
  });
});
