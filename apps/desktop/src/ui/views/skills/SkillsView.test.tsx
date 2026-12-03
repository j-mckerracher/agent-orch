import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
import { SkillsView } from "./SkillsView";
import { SKILLS_UNSUPPORTED_REASON } from "./skillsModel";

const SHA = "9f8e7d6c5b4a39281706f5e4d3c2b1a0ffeeddcc";
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

async function renderSkills(configure?: (fake: FakeDaemon) => void) {
  const fake = new FakeDaemon();
  configure?.(fake);
  const services = createServices({
    connector: fake,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
  });
  stops.push(() => {
    services.connection.stop();
    services.data.dispose();
  });
  services.connection.start();
  await until(() => services.connection.getSnapshot().status === "connected", "connected");
  render(
    <ServicesProvider services={services}>
      <SkillsView />
    </ServicesProvider>,
  );
  return { fake, user: userEvent.setup() };
}

async function openAddTab(user: UserEvent) {
  await user.click(await screen.findByRole("tab", { name: "Add" }));
}

describe("SkillsView installed tab", () => {
  it("lists each root with its path and the counts the daemon reports", async () => {
    await renderSkills();
    const agents = await screen.findByRole("region", { name: "Personal agents" });
    expect(within(agents).getByText("/home/test/.agents/skills")).toBeInTheDocument();
    expect(within(agents).getByText("2 skills, 1 with errors")).toBeInTheDocument();
    expect(within(screen.getByRole("region", { name: "Personal Claude" })).getByText("2 skills")).toBeInTheDocument();
  });

  it("notes the hidden entries a root skipped", async () => {
    await renderSkills();
    expect(
      await screen.findByText("Skipped 1 hidden entry: /home/test/.agents/skills/.archive (hidden folder)."),
    ).toBeInTheDocument();
  });

  it("filters skills by name or description without regard to case", async () => {
    const { user } = await renderSkills();
    const search = await screen.findByRole("searchbox", { name: "Search skills" });
    await user.type(search, "PAPERS");
    expect(screen.getByRole("listitem", { name: "summarize-papers" })).toBeInTheDocument();
    expect(screen.queryByRole("listitem", { name: "pdf-tools" })).not.toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Personal Claude" })).not.toBeInTheDocument();
    await user.clear(search);
    await user.type(search, "reads and writes");
    expect(screen.getByRole("listitem", { name: "pdf-tools" })).toBeInTheDocument();
    expect(screen.queryByRole("listitem", { name: "summarize-papers" })).not.toBeInTheDocument();
  });

  it("says when no skill matches the search", async () => {
    const { user } = await renderSkills();
    await user.type(await screen.findByRole("searchbox", { name: "Search skills" }), "zzz");
    expect(screen.getByRole("status")).toHaveTextContent('No skill matches "zzz".');
  });

  it("shows a malformed skill with its errors instead of hiding it", async () => {
    await renderSkills();
    const broken = await screen.findByRole("listitem", { name: "broken-notes" });
    expect(within(broken).getByText("SKILL.md has no name field.")).toBeInTheDocument();
    expect(within(broken).getByText("No description: its SKILL.md has none that can be read.")).toBeInTheDocument();
  });

  it("says where a skill loads and that Restricted and Extended are not observed", async () => {
    await renderSkills();
    const summarize = await screen.findByRole("listitem", { name: "summarize-papers" });
    const loads = within(summarize).getByRole("list", { name: "Loads for summarize-papers" });
    expect(within(loads).getByText("Codex: Auto, Full")).toBeInTheDocument();
    expect(within(loads).getByText("OMP: Auto, Full")).toBeInTheDocument();
    expect(within(summarize).getByText("Restricted and Extended: not observed.")).toBeInTheDocument();
  });

  it("names the copy that wins for a harness when a skill is shadowed", async () => {
    await renderSkills();
    const project = within(await screen.findByRole("list", { name: "Skills in Project Claude" })).getByRole("listitem", {
      name: "research-notes",
    });
    expect(
      within(project).getByText("Claude Code: hidden, because the copy at /home/test/.claude/skills/research-notes wins."),
    ).toBeInTheDocument();
  });

  it("offers Uninstall only on skills this app installed into an install-target root", async () => {
    await renderSkills();
    const pdf = await screen.findByRole("listitem", { name: "pdf-tools" });
    expect(within(pdf).getByRole("button", { name: "Uninstall pdf-tools" })).toBeInTheDocument();
    const helper = screen.getByRole("listitem", { name: "repo-helper" });
    expect(within(helper).queryByRole("button", { name: /^Uninstall/ })).not.toBeInTheDocument();
    const [notInstalledHere] = screen.getAllByRole("listitem", { name: "research-notes" });
    expect(within(notInstalledHere).queryByRole("button", { name: /^Uninstall/ })).not.toBeInTheDocument();
  });

  it("removes a skill only after the confirmation and then shows the list without it", async () => {
    const { fake, user } = await renderSkills();
    await user.click(await screen.findByRole("button", { name: "Uninstall pdf-tools" }));
    await user.click(within(screen.getByRole("dialog", { name: "Uninstall pdf-tools?" })).getByRole("button", { name: "Uninstall" }));
    await waitFor(() => expect(screen.queryByRole("listitem", { name: "pdf-tools" })).not.toBeInTheDocument());
    expect(fake.callsTo("skills.uninstall")[0]?.params).toMatchObject({ root_id: "root-claude", name: "pdf-tools" });
    expect(screen.getByText("Uninstalled pdf-tools.")).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("leaves the skill in place when its uninstall confirmation is cancelled", async () => {
    const { fake, user } = await renderSkills();
    await user.click(await screen.findByRole("button", { name: "Uninstall pdf-tools" }));
    await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByRole("listitem", { name: "pdf-tools" })).toBeInTheDocument();
    expect(fake.callsTo("skills.uninstall")).toHaveLength(0);
  });

  it("sends a fresh idempotency key with each uninstall", async () => {
    const { fake, user } = await renderSkills();
    for (const name of ["pdf-tools", "summarize-papers"]) {
      await user.click(await screen.findByRole("button", { name: `Uninstall ${name}` }));
      await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Uninstall" }));
      await waitFor(() => expect(screen.queryByRole("listitem", { name })).not.toBeInTheDocument());
    }
    const keys = fake.callsTo("skills.uninstall").map((call) => {
      const { params } = call;
      return typeof params === "object" && params !== null && "idempotency_key" in params ? params.idempotency_key : undefined;
    });
    expect(keys).toHaveLength(2);
    expect(keys[0]).toMatch(UUID);
    expect(keys[1]).not.toBe(keys[0]);
  });

  it("disables Uninstall with the approver notice when this app did not start the service", async () => {
    await renderSkills((fake) => {
      fake.approver = false;
    });
    expect(await screen.findByText(APPROVER_REQUIRED_NOTICE)).toBeInTheDocument();
    expect(await screen.findByRole("button", { name: "Uninstall pdf-tools" })).toBeDisabled();
  });

  it("shows the install history the daemon reports", async () => {
    await renderSkills();
    const history = await screen.findByRole("region", { name: "Install history" });
    expect(within(history).getByText("Installed pdf-tools from /src/pdf-tools.")).toBeInTheDocument();
  });
});

describe("SkillsView add tab", () => {
  it("checks the agents folder by default and says Claude reads its folder only at Full", async () => {
    const { user } = await renderSkills();
    await openAddTab(user);
    expect(screen.getByRole("checkbox", { name: /Personal agents/ })).toBeChecked();
    expect(screen.getByRole("checkbox", { name: /Personal Claude/ })).not.toBeChecked();
    expect(screen.getByText("Claude Code reads this folder only at Full.")).toBeInTheDocument();
  });

  it("keeps Review disabled until a folder path is entered", async () => {
    const { user } = await renderSkills();
    await openAddTab(user);
    expect(screen.getByRole("button", { name: "Review" })).toBeDisabled();
    expect(screen.getByText("Enter the path of a folder.")).toBeInTheDocument();
  });

  it("reviews a local folder with the full SKILL.md, every file's text and an executable marker", async () => {
    const { fake, user } = await renderSkills();
    await openAddTab(user);
    await user.type(screen.getByLabelText("Folder path"), "/Users/you/pdf-tools");
    await user.click(screen.getByRole("button", { name: "Review" }));
    expect(await screen.findByRole("heading", { name: "Review pdf-tools" })).toBeInTheDocument();
    expect(fake.callsTo("skills.stage")[0]?.params).toEqual({
      source: { kind: "folder", path: "/Users/you/pdf-tools" },
      targets: ["root-agents"],
    });
    expect(screen.getByRole("article", { name: "SKILL.md" })).toHaveTextContent("Use pdftotext to read a PDF.");
    const script = screen.getByRole("article", { name: "scripts/extract.sh" });
    expect(within(script).getByText("Executable")).toBeInTheDocument();
    expect(script).toHaveTextContent('pdftotext "$1" -');
    expect(screen.getByRole("article", { name: "assets/icon.bin" })).toHaveTextContent("Not shown as text");
  });

  it("stages a git URL with its ref and subfolder and shows the full commit SHA", async () => {
    const { fake, user } = await renderSkills((daemon) => {
      daemon.skillStageDefaults = { commit: SHA };
    });
    await openAddTab(user);
    await user.click(screen.getByRole("radio", { name: "Git repository" }));
    await user.type(screen.getByLabelText("Git URL"), "https://github.com/acme/skills.git");
    await user.type(screen.getByLabelText("Ref, optional"), "v1.2.0");
    await user.type(screen.getByLabelText("Subfolder, optional"), "skills/pdf");
    await user.click(screen.getByRole("button", { name: "Review" }));
    expect(await screen.findByText(`Commit ${SHA}`)).toBeInTheDocument();
    expect(fake.callsTo("skills.stage")[0]?.params).toEqual({
      source: { kind: "git", url: "https://github.com/acme/skills.git", ref: "v1.2.0", subpath: "skills/pdf" },
      targets: ["root-agents"],
    });
  });

  it("blocks Install on an error and lets an unexpected_fields error through", async () => {
    const { user } = await renderSkills((daemon) => {
      daemon.skillStageDefaults = {
        errors: [{ code: "unexpected_fields", message: "Unexpected fields in frontmatter: sources." }],
      };
    });
    await openAddTab(user);
    await user.type(screen.getByLabelText("Folder path"), "/Users/you/pdf-tools");
    await user.click(screen.getByRole("button", { name: "Review" }));
    expect(await screen.findByText("Unexpected fields in frontmatter: sources.")).toBeInTheDocument();
    expect(screen.getByText("Does not block the install.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Install" })).toBeEnabled();
  });

  it("disables Install and says why when the staged skill has a blocking error", async () => {
    const { user } = await renderSkills((daemon) => {
      daemon.skillStageDefaults = { errors: [{ code: "missing_name", message: "SKILL.md has no name field." }] };
    });
    await openAddTab(user);
    await user.type(screen.getByLabelText("Folder path"), "/Users/you/pdf-tools");
    await user.click(screen.getByRole("button", { name: "Review" }));
    expect(await screen.findByRole("button", { name: "Install" })).toBeDisabled();
    expect(screen.getByText("Fix the errors above before installing.")).toBeInTheDocument();
  });

  it("gates Install on the replacement checkbox when the name already exists", async () => {
    const { fake, user } = await renderSkills((daemon) => {
      daemon.skillStageDefaults = {
        conflicts: [{ root_id: "root-agents", path: "/home/test/.agents/skills/pdf-tools" }],
      };
    });
    await openAddTab(user);
    await user.type(screen.getByLabelText("Folder path"), "/Users/you/pdf-tools");
    await user.click(screen.getByRole("button", { name: "Review" }));
    const install = await screen.findByRole("button", { name: "Install" });
    expect(install).toBeDisabled();
    await user.click(screen.getByRole("checkbox", { name: "Replace the existing skill" }));
    expect(install).toBeEnabled();
    await user.click(install);
    expect(await screen.findByText("Installed pdf-tools.")).toBeInTheDocument();
    expect(fake.callsTo("skills.install")[0]?.params).toMatchObject({ stage_id: "stage-1", overwrite: true });
  });

  it("discards the staged copy when the review is cancelled", async () => {
    const { fake, user } = await renderSkills();
    await openAddTab(user);
    await user.type(screen.getByLabelText("Folder path"), "/Users/you/pdf-tools");
    await user.click(screen.getByRole("button", { name: "Review" }));
    await screen.findByRole("heading", { name: "Review pdf-tools" });
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("heading", { name: "Review pdf-tools" })).not.toBeInTheDocument());
    expect(fake.callsTo("skills.discard")[0]?.params).toEqual({ stage_id: "stage-1" });
  });
});

describe("SkillsView without a current daemon", () => {
  it("shows the unsupported notice and sends no skills request without the skills capability", async () => {
    const { fake } = await renderSkills((daemon) => {
      daemon.unknownCapabilities = ["skills"];
    });
    expect(await screen.findByText(SKILLS_UNSUPPORTED_REASON)).toBeInTheDocument();
    expect(fake.callsTo("skills.list")).toHaveLength(0);
    expect(screen.queryByRole("tab", { name: "Installed" })).not.toBeInTheDocument();
  });

  it("shows fixture skills with a placeholder badge when no daemon is connected", async () => {
    render(
      <ServicesProvider services={createServices({})}>
        <SkillsView />
      </ServicesProvider>,
    );
    expect(await screen.findByRole("list", { name: "Skills in Personal agents" })).toBeInTheDocument();
    expect(screen.getByText("PLACEHOLDER (D17)")).toBeInTheDocument();
  });
});
