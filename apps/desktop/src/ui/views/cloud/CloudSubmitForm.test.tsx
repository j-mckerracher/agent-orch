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
});
