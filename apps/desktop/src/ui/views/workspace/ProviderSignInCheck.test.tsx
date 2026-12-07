import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { ProviderSignInCheck } from "./ProviderSignInCheck";

afterEach(cleanup);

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

  it("clears a pending login flow once refresh reports the provider signed in", async () => {
    const onRefresh = vi.fn().mockResolvedValue({
      providers: [{ id: "anthropic", name: "Anthropic", available: true, authenticated: true }],
    });
    const onLogin = vi.fn().mockResolvedValue({
      provider: "anthropic",
      state: "pending",
      verification_url: "https://example.test/device",
      user_code: "WXYZ-5678",
      detail: "Complete login in your browser.",
    });

    render(
      <ProviderSignInCheck
        providers={[{ id: "anthropic", name: "Anthropic", available: true, authenticated: false }]}
        onRefresh={onRefresh}
        onLogin={onLogin}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    expect(await screen.findByText("WXYZ-5678")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => {
      expect(onRefresh).toHaveBeenCalledTimes(1);
      expect(screen.queryByText("WXYZ-5678")).toBeNull();
      expect(screen.queryByText("https://example.test/device")).toBeNull();
    });
  });

  it("renders failed login responses as an alert with fallback detail", async () => {
    const onRefresh = vi.fn().mockResolvedValue({ providers: [] });
    const onLogin = vi
      .fn()
      .mockResolvedValueOnce({ provider: "anthropic", state: "failed", detail: "Device code expired." })
      .mockResolvedValueOnce({ provider: "anthropic", state: "failed" });

    render(
      <ProviderSignInCheck
        providers={[{ id: "anthropic", name: "Anthropic", available: true, authenticated: false }]}
        onRefresh={onRefresh}
        onLogin={onLogin}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Device code expired.");

    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    await waitFor(() => {
      expect(screen.getByRole("alert")).toHaveTextContent("Sign-in failed.");
    });
  });

  it("replaces a pending login with its failure when Refresh reports the attempt failed", async () => {
    const onRefresh = vi.fn().mockResolvedValue({
      providers: [{ id: "anthropic", name: "Anthropic", available: true, authenticated: false }],
      logins: [
        { provider: "anthropic", state: "failed", verification_url: null, user_code: null, detail: "Device code expired." },
      ],
    });
    const onLogin = vi.fn().mockResolvedValue({
      provider: "anthropic",
      state: "pending",
      verification_url: "https://example.test/device",
      user_code: "WXYZ-5678",
      detail: "Complete login in your browser.",
    });

    render(
      <ProviderSignInCheck
        providers={[{ id: "anthropic", name: "Anthropic", available: true, authenticated: false }]}
        onRefresh={onRefresh}
        onLogin={onLogin}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    expect(await screen.findByText("WXYZ-5678")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Device code expired.");
    expect(screen.queryByText("WXYZ-5678")).toBeNull();
  });

  it("holds Refresh pending while the check runs, then reports the status is refreshed", async () => {
    let finish = (): void => {};
    const onRefresh = vi
      .fn()
      .mockImplementation(() => new Promise((resolve) => (finish = () => resolve({ providers: [] }))));
    render(<ProviderSignInCheck providers={[]} onRefresh={onRefresh} onLogin={vi.fn()} />);

    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(screen.getByRole("button", { name: "Refresh" })).toHaveAttribute("aria-busy", "true");
    finish();
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Sign-in status refreshed."));
  });

  it("shows a failed refresh with Retry, and Retry checks again", async () => {
    const onRefresh = vi
      .fn()
      .mockRejectedValueOnce(new Error("the daemon did not answer"))
      .mockResolvedValueOnce({ providers: [] });
    render(<ProviderSignInCheck providers={[]} onRefresh={onRefresh} onLogin={vi.fn()} />);

    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Sign-in status could not be refreshed.");

    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Sign-in status refreshed."));
    expect(onRefresh).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
