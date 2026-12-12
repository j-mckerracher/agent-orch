import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { createFixtureSources } from "../sources/fixtures";
import { FakeDaemon } from "../test/fakeDaemon";
import { CloudSignInBanner } from "./CloudSignInBanner";
import { createServices } from "./createServices";
import { ServicesProvider, type Services } from "./services";

const started: Services[] = [];
afterEach(() => {
  for (const services of started.splice(0)) services.connection.stop();
});

async function mountBanner(fake: FakeDaemon, options?: { bridge?: boolean; connect?: boolean }) {
  const bridge = options?.bridge ?? true;
  const connect = options?.connect ?? true;
  const services = createServices({
    connector: bridge ? fake : undefined,
    sources: createFixtureSources(),
    connection: { requestTimeoutMs: 250, backoffMs: [5] },
  });
  started.push(services);
  const view = render(
    <ServicesProvider services={services}>
      <CloudSignInBanner />
    </ServicesProvider>,
  );
  if (bridge && connect) {
    services.connection.start();
    await waitFor(() => expect(services.connection.getSnapshot().status).toBe("connected"));
  }
  return { ...view, user: userEvent.setup(), services };
}

describe("CloudSignInBanner", () => {
  it("stays hidden when cloud sign-in is valid or cloud is not configured", async () => {
    const signedIn = new FakeDaemon();
    signedIn.stub("cloud.check_sign_in", { status: "signed_in" });
    const first = await mountBanner(signedIn);
    await waitFor(() => expect(signedIn.callsTo("cloud.check_sign_in")).toHaveLength(1));
    expect(screen.queryByTestId("cloud-sign-in-banner")).not.toBeInTheDocument();
    first.unmount();

    const unconfigured = new FakeDaemon();
    unconfigured.stub("cloud.check_sign_in", { status: "not_configured" });
    await mountBanner(unconfigured);
    await waitFor(() => expect(unconfigured.callsTo("cloud.check_sign_in")).toHaveLength(1));
    expect(screen.queryByTestId("cloud-sign-in-banner")).not.toBeInTheDocument();
  });

  it("stays hidden in fixture mode, while disconnected, or when background check fails", async () => {
    const fixture = new FakeDaemon();
    fixture.stub("cloud.check_sign_in", { status: "sign_in_required", command: "gcloud auth login" });
    const a = await mountBanner(fixture, { bridge: false, connect: false });
    expect(screen.queryByTestId("cloud-sign-in-banner")).not.toBeInTheDocument();
    expect(fixture.callsTo("cloud.check_sign_in")).toHaveLength(0);
    a.unmount();

    const failing = new FakeDaemon();
    failing.failNext("cloud.check_sign_in", { code: -32601, message: "method not found" });
    await mountBanner(failing);
    await waitFor(() => expect(failing.callsTo("cloud.check_sign_in")).toHaveLength(1));
    expect(screen.queryByTestId("cloud-sign-in-banner")).not.toBeInTheDocument();
  });

  it("alerts the user with the remediation command and clears once Check sign-in succeeds", async () => {
    const fake = new FakeDaemon();
    fake.stub("cloud.check_sign_in", {
      status: "sign_in_required",
      command: "gcloud auth application-default login",
    });
    const { user } = await mountBanner(fake);

    const banner = await screen.findByTestId("cloud-sign-in-banner");
    expect(banner).toHaveAttribute("role", "alert");
    expect(banner).toHaveTextContent("Cloud sign-in required");
    expect(banner).toHaveTextContent("gcloud auth application-default login");

    fake.stub("cloud.check_sign_in", { status: "signed_in" });
    await user.click(screen.getByRole("button", { name: "Check sign-in" }));

    await waitFor(() => expect(screen.queryByTestId("cloud-sign-in-banner")).not.toBeInTheDocument());
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(2);
  });

  it("shows an inline error when a manual re-check returns unreachable", async () => {
    const fake = new FakeDaemon();
    fake.stub("cloud.check_sign_in", { status: "sign_in_required", command: "gcloud auth login" });
    const { user } = await mountBanner(fake);

    await screen.findByTestId("cloud-sign-in-banner");
    fake.stub("cloud.check_sign_in", { status: "unreachable" });
    await user.click(screen.getByRole("button", { name: "Check sign-in" }));

    expect(await screen.findByTestId("cloud-sign-in-error")).toHaveTextContent(
      "Could not verify cloud sign-in. Try again.",
    );
  });

  it("shows daemon detail guidance when no login command applies", async () => {
    const fake = new FakeDaemon();
    fake.stub("cloud.check_sign_in", {
      status: "sign_in_required",
      detail: "gcloud was not found; install the Google Cloud SDK or set AGENT_ORCH_GCLOUD to its path",
    });
    await mountBanner(fake);

    const banner = await screen.findByTestId("cloud-sign-in-banner");
    expect(banner).toHaveTextContent("gcloud was not found; install the Google Cloud SDK");
  });
});
