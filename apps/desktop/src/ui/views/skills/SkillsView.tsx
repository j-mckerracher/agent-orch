/** Skills (`#/skills`): the skills on this machine and where each loads, and the Add tab that installs one. Rendered inside the shell's `main` landmark, so it adds none. */
import { useState } from "react";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import { notOk, observation } from "../../../sources/surfaces/result";
import type { SkillsSnapshot } from "../../../sources/surfaces/types";
import { useGate, useServices, useSurface } from "../../services";
import { Button } from "../../theme";
import { Notice, PlaceholderBadge } from "../../widgets";
import { WsTabs } from "../workstreams/WsTabs";
import { AddSkill } from "./AddSkill";
import { InstalledSkills } from "./InstalledSkills";
import { SKILLS_UNSUPPORTED_REASON } from "./skillsModel";
import "../workstreams/workstreams.css";
import "./skills.css";

export function SkillsView() {
  const { surfaces } = useServices();
  const gate = useGate();
  const source = surfaces.skills;
  const live = source.provenance.kind === "daemon";
  const supported = !live || gate.connection.capabilities.includes("skills");
  const [revision, setRevision] = useState(0);
  const loaded = useSurface(
    () =>
      supported
        ? source.list()
        : Promise.resolve(notOk<SkillsSnapshot>(source.provenance, "unsupported", SKILLS_UNSUPPORTED_REASON, observation(Date.now()))),
    "skills",
    source.provenance,
    { reloadOn: revision },
  );
  const locked = live && !(gate.connected && gate.connection.approver);
  const changed = () => setRevision((value) => value + 1);

  let body;
  if (loaded.status === "loading") {
    body = <p role="status">Loading skills…</p>;
  } else if (loaded.status === "ok") {
    const snapshot = loaded.data;
    body = (
      <WsTabs
        label="Skills"
        tabs={[
          {
            id: "installed",
            label: "Installed",
            content: <InstalledSkills snapshot={snapshot} locked={locked} onChanged={changed} />,
          },
          {
            id: "add",
            label: "Add",
            content: <AddSkill roots={snapshot.roots} locked={locked} onInstalled={changed} />,
          },
        ]}
      />
    );
  } else if (loaded.status === "unsupported") {
    body = <Notice tone="warn" role="status">{loaded.reason}</Notice>;
  } else {
    body = (
      <>
        <Notice tone="warn" role="status">
          Skills could not be read. {loaded.reason}
        </Notice>
        <Button onClick={changed}>Retry</Button>
      </>
    );
  }

  return (
    <section className="ws-view skills-view" aria-label="Skills" data-testid="skills-view">
      <header className="ws-head">
        <div className="ws-title-row">
          <h1>Skills</h1>
          {!live && <PlaceholderBadge provenance={source.provenance} compact />}
        </div>
        <p className="ws-subtle">Skills load from the folders below. Each skill shows the harnesses and levels it was seen to load at.</p>
      </header>
      {locked && <Notice tone="warn" role="status">{APPROVER_REQUIRED_NOTICE}</Notice>}
      {body}
    </section>
  );
}
