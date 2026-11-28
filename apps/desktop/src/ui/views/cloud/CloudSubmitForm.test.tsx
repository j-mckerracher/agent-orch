/**
 * DPES-882: the cloud form sends the task id and nothing else. The daemon refuses a caller assignment id, so the form
 * offers no field for one.
 */
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
import { CloudSubmitForm } from "./CloudSubmitForm";
import { DaemonError, presentError } from "../../../daemon/errors";

describe("CloudSubmitForm", () => {
  it("submits the task id alone and offers no assignment id field", async () => {
    const services = createServices({});
    const submit = vi.spyOn(services.data, "submitCloudRun").mockResolvedValue({
      ok: true,
      value: { run_id: "run-1", request_uuid: "req-1", status: "queued" },
    });
    render(
      <ServicesProvider services={services}>
        <CloudSubmitForm onSubmitted={vi.fn()} />
      </ServicesProvider>,
    );

    expect(screen.queryByLabelText(/assignment/i)).toBeNull();
    const user = userEvent.setup();
    await user.type(screen.getByLabelText("Task id"), "task-1");
    await user.click(screen.getByRole("button", { name: "Submit run" }));

    await waitFor(() => expect(submit).toHaveBeenCalledTimes(1));
    expect(submit.mock.calls[0][0]).toEqual({ task_id: "task-1" });
  });

  it("shows a capacity refusal with its reason and next step", async () => {
    const services = createServices({});
    vi.spyOn(services.data, "submitCloudRun").mockResolvedValue({
      ok: false,
      error: DaemonError.fromRpc(-32029, "cloud capacity is exhausted; retry later"),
    });
    render(
      <ServicesProvider services={services}>
        <CloudSubmitForm onSubmitted={vi.fn()} />
      </ServicesProvider>,
    );
    const user = userEvent.setup();
    await user.type(screen.getByLabelText("Task id"), "task-1");
    await user.click(screen.getByRole("button", { name: "Submit run" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "The cloud has no free slot, or an upload for this task is already running.",
    );
  });

  it("keeps the generic capacity message for non-submit actions", () => {
    const error = DaemonError.fromRpc(-32029, "cloud capacity is exhausted; retry later");
    const generic = presentError(error);
    expect(generic.reason).toBe("Cloud capacity is full right now.");
    expect(generic.nextStep).not.toMatch(/refresh the task|running upload/i);
  });

  it("says the upload outcome is unknown, never the typed code", async () => {
    const services = createServices({});
    vi.spyOn(services.data, "submitCloudRun").mockResolvedValue({
      ok: false,
      error: DaemonError.fromRpc(-32602, "awaiting_settlement"),
    });
    render(
      <ServicesProvider services={services}>
        <CloudSubmitForm onSubmitted={vi.fn()} />
      </ServicesProvider>,
    );
    const user = userEvent.setup();
    await user.type(screen.getByLabelText("Task id"), "task-1");
    await user.click(screen.getByRole("button", { name: "Submit run" }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("the upload outcome is unknown and the run is awaiting settlement");
    expect(alert).not.toHaveTextContent("awaiting_settlement");
  });

  it("says a finished run already existed, with its task state", async () => {
    const services = createServices({});
    vi.spyOn(services.data, "submitCloudRun").mockResolvedValue({
      ok: true,
      value: { run_id: "run-1", request_uuid: "req-1", status: "failed" },
    });
    render(
      <ServicesProvider services={services}>
        <CloudSubmitForm onSubmitted={vi.fn()} />
      </ServicesProvider>,
    );
    const user = userEvent.setup();
    await user.type(screen.getByLabelText("Task id"), "task-1");
    await user.click(screen.getByRole("button", { name: "Submit run" }));

    expect(await screen.findByText("Run run-1 already existed; its task is failed.")).toBeInTheDocument();
  });
});
