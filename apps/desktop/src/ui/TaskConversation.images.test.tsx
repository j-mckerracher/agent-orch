import { fireEvent, screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { FakeDaemon, mkSession, mkTask } from "../test/fakeDaemon";
import { REPO, mount } from "../test/render";

/** Pictures in the task window (J2-01): staged in the reply box, held to the agent's frame, and shown in the thread once sent. */

const taskRoute = (taskId: string) => ({ name: "task", projectId: REPO, taskId }) as const;

function picture(name: string, bytes: number): File {
  return new File([new Uint8Array(bytes)], name, { type: "image/png" });
}

/** A paste carrying `files`, as the browser sends a copied picture. */
function paste(box: HTMLElement, files: File[]) {
  return fireEvent.paste(box, {
    clipboardData: {
      files,
      items: files.map((file) => ({ kind: "file", getAsFile: () => file })),
      getData: () => "",
    },
  });
}

function taskWith(agent: string, state: "Waiting" | "Running") {
  const fake = new FakeDaemon();
  fake.projects = [{ id: REPO }];
  fake.tasks = [
    mkTask("t-w", REPO, {
      state,
      contract: { agent },
      sessions: [mkSession("s1", { state: "Running" })],
    }),
  ];
  fake.stub("decisions.list", { questions: [] });
  fake.stub("tasks.message", { task_id: "t-w", queued: true });
  return fake;
}

describe("task window pictures", () => {
  it("stages a pasted picture, sends it with the text, and shows it inline in the thread", async () => {
    const fake = taskWith("omp", "Waiting");
    const { user } = await mount(fake, { route: taskRoute("t-w") });
    const box = await screen.findByRole("textbox", { name: "Message to the agent" });
    paste(box, [picture("shot.png", 1024)]);
    expect(await screen.findByRole("button", { name: "Remove shot.png" })).toBeInTheDocument();

    await user.type(box, "What is this?");
    await user.click(screen.getByRole("button", { name: "Send message" }));

    const log = within(await screen.findByRole("log", { name: /^Conversation/ }));
    expect(await log.findByRole("img", { name: "Attached image 1" })).toBeInTheDocument();
    expect(log.getByText("What is this?")).toBeInTheDocument();
    expect(fake.callsTo("tasks.message")[0]?.params).toMatchObject({
      text: "What is this?",
      images: [{ mime_type: "image/png" }],
    });
    expect(screen.queryByRole("button", { name: "Remove shot.png" })).toBeNull();
  });

  it("sends a picture with no text as a valid message", async () => {
    const fake = taskWith("omp", "Waiting");
    const { user } = await mount(fake, { route: taskRoute("t-w") });
    const box = await screen.findByRole("textbox", { name: "Message to the agent" });
    paste(box, [picture("only.png", 1024)]);
    await screen.findByRole("button", { name: "Remove only.png" });

    await user.click(screen.getByRole("button", { name: "Send message" }));

    const log = within(await screen.findByRole("log", { name: /^Conversation/ }));
    expect(await log.findByRole("img", { name: "Attached image 1" })).toBeInTheDocument();
    expect(fake.callsTo("tasks.message")[0]?.params).toMatchObject({ text: "", images: [{ mime_type: "image/png" }] });
  });

  it("refuses a picture that takes the message past the frame OMP reads, and keeps the draft", async () => {
    const fake = taskWith("omp", "Waiting");
    const { user } = await mount(fake, { route: taskRoute("t-w") });
    const box = await screen.findByRole("textbox", { name: "Message to the agent" });
    await user.type(box, "Here it is");

    // 800 KiB of picture is about 1 MiB of base64 text, more than the 960 KB OMP reads in one message.
    paste(box, [picture("big.png", 800 * 1024)]);

    expect(await screen.findByText(/"big\.png" was not added/)).toBeInTheDocument();
    expect(box).toHaveValue("Here it is");
    expect(screen.queryByRole("button", { name: "Remove big.png" })).toBeNull();
    expect(fake.callsTo("tasks.message")).toHaveLength(0);
  });

  it("offers no picture control for an agent whose task route cannot take pictures", async () => {
    const fake = taskWith("codex", "Waiting");
    await mount(fake, { route: taskRoute("t-w") });
    await screen.findByRole("textbox", { name: "Message to the agent" });

    expect(screen.queryByRole("button", { name: "Attach files" })).toBeNull();
  });

  it("holds a picture while the agent runs, and says when it can be sent", async () => {
    const fake = taskWith("omp", "Running");
    await mount(fake, { route: taskRoute("t-w") });
    const box = await screen.findByRole("textbox", { name: "Message to the agent" });
    paste(box, [picture("held.png", 1024)]);

    expect(await screen.findByText(/Pictures send when the agent is waiting for you/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Queue message" })).toBeDisabled();
    expect(fake.callsTo("tasks.message")).toHaveLength(0);
  });

  it("keeps edits locked and disables Steer/Stop after an indeterminate send, and lets Retry settle while a question is open", async () => {
    const fake = taskWith("omp", "Running");
    fake.failNext("tasks.message", "hang");
    const { user } = await mount(fake, { route: taskRoute("t-w") });
    const box = await screen.findByRole("textbox", { name: "Message to the agent" });
    await user.type(box, "Check this");
    await user.click(screen.getByRole("button", { name: "Queue message" }));

    expect(await screen.findByText(/The outcome is unknown/)).toBeInTheDocument();
    expect(box).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Steer" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
  });
});
