/** The Installed tab: search, the skills grouped by the folder they load from, Uninstall behind a confirmation, and the install history. */
import { useState } from "react";
import { asDaemonError } from "../../../daemon/errors";
import type { SkillDiagnostic, SkillEntry, SkillRoot, SkillsSnapshot } from "../../../sources/surfaces/types";
import { Dialog } from "../../Dialog";
import { useServices } from "../../services";
import { Button, Pill } from "../../theme";
import { Notice, failureText } from "../../widgets";
import {
  NOT_OBSERVED_NOTE,
  NO_LOADS_TEXT,
  countText,
  groupByRoot,
  historyText,
  loadsText,
  shadowText,
  sourceText,
  tokensText,
  type RootGroup,
} from "./skillsModel";

interface Announcement {
  kind: "ok" | "bad";
  text: string;
}

export function InstalledSkills({
  snapshot,
  locked,
  onChanged,
}: {
  snapshot: SkillsSnapshot;
  locked: boolean;
  onChanged: () => void;
}) {
  const { surfaces } = useServices();
  const [query, setQuery] = useState("");
  const [pending, setPending] = useState<SkillEntry | null>(null);
  const [busy, setBusy] = useState(false);
  const [announcement, setAnnouncement] = useState<Announcement | null>(null);
  const groups = groupByRoot(snapshot, query);

  const uninstall = async (skill: SkillEntry) => {
    setBusy(true);
    setAnnouncement(null);
    try {
      const receipt = await surfaces.skills.uninstall(skill.rootId, skill.name);
      setAnnouncement({ kind: "ok", text: receipt.simulated ? (receipt.notice ?? "") : `Uninstalled ${skill.name}.` });
      onChanged();
    } catch (error) {
      setAnnouncement({ kind: "bad", text: failureText(`Uninstalling ${skill.name}`, asDaemonError(error)) });
    } finally {
      setBusy(false);
      setPending(null);
    }
  };

  return (
    <div className="skills-installed">
      <input
        type="search"
        aria-label="Search skills"
        placeholder="Search by name or description"
        autoComplete="off"
        value={query}
        onChange={(event) => setQuery(event.target.value)}
      />
      {announcement !== null &&
        (announcement.kind === "ok" ? (
          <p role="status">{announcement.text}</p>
        ) : (
          <Notice tone="bad" role="alert">
            {announcement.text}
          </Notice>
        ))}
      {groups.length === 0 ? (
        <p role="status">
          {query.trim() === "" ? "No skill folders were reported." : `No skill matches "${query.trim()}".`}
        </p>
      ) : (
        groups.map((group) => (
          <RootSection key={group.root.id} group={group} locked={locked} onUninstall={setPending} />
        ))
      )}
      <section className="skills-group" aria-label="Install history">
        <h3>Install history</h3>
        {snapshot.history.length === 0 ? (
          <p className="skills-hint">Nothing has been installed or removed yet.</p>
        ) : (
          <ul className="skills-plain">
            {snapshot.history.map((row) => (
              <li key={`${row.atMs}:${row.path}`}>
                <span className="skills-meta">{new Date(row.atMs).toLocaleString()}</span> {historyText(row)}
              </li>
            ))}
          </ul>
        )}
      </section>
      {pending !== null && (
        <Dialog
          title={`Uninstall ${pending.name}?`}
          onClose={() => setPending(null)}
          footer={
            <>
              <Button onClick={() => setPending(null)} disabled={busy}>
                Cancel
              </Button>
              <Button variant="danger" pending={busy} onClick={() => void uninstall(pending)}>
                Uninstall
              </Button>
            </>
          }
        >
          <p>This removes the folder {pending.path}. Other skills and the install history stay as they are.</p>
        </Dialog>
      )}
    </div>
  );
}

function RootSection({
  group,
  locked,
  onUninstall,
}: {
  group: RootGroup;
  locked: boolean;
  onUninstall: (skill: SkillEntry) => void;
}) {
  const { root, skills } = group;
  return (
    <section className="skills-group" aria-label={root.label}>
      <div className="skills-group-head">
        <h3>{root.label}</h3>
        <code className="skills-path">{root.path}</code>
        <span className="skills-meta">{countText(root)}</span>
      </div>
      {!root.exists && <p className="skills-hint">This folder does not exist yet.</p>}
      {root.skipped.length > 0 && <SkippedNote root={root} />}
      {skills.length === 0 ? (
        <p className="skills-hint">No skills in this folder.</p>
      ) : (
        <ul className="skills-list" aria-label={`Skills in ${root.label}`}>
          {skills.map((skill) => (
            <SkillRow
              key={skill.path}
              skill={skill}
              installTarget={root.installTarget}
              locked={locked}
              onUninstall={onUninstall}
            />
          ))}
        </ul>
      )}
    </section>
  );
}

function SkippedNote({ root }: { root: SkillRoot }) {
  const entries = root.skipped.map((entry) => `${entry.path} (${entry.reason})`).join("; ");
  const noun = root.skipped.length === 1 ? "entry" : "entries";
  return (
    <p className="skills-note">
      Skipped {root.skipped.length} hidden {noun}: {entries}.
    </p>
  );
}

function SkillRow({
  skill,
  installTarget,
  locked,
  onUninstall,
}: {
  skill: SkillEntry;
  installTarget: boolean;
  locked: boolean;
  onUninstall: (skill: SkillEntry) => void;
}) {
  return (
    <li className="skills-row" aria-label={skill.name}>
      <div className="skills-row-head">
        <span className="skills-name">{skill.name}</span>
        {installTarget && skill.installed?.event === "install" && (
          <Button aria-label={`Uninstall ${skill.name}`} disabled={locked} onClick={() => onUninstall(skill)}>
            Uninstall
          </Button>
        )}
      </div>
      <p>{skill.description ?? "No description: its SKILL.md has none that can be read."}</p>
      <p className="skills-meta">{tokensText(skill.descriptionTokens)}</p>
      {skill.loadedBy.length === 0 ? (
        <p className="skills-hint">{NO_LOADS_TEXT}</p>
      ) : (
        <ul className="skills-loads" aria-label={`Loads for ${skill.name}`}>
          {skill.loadedBy.map((entry) => (
            <li key={entry.agent}>{loadsText(entry)}</li>
          ))}
        </ul>
      )}
      <p className="skills-hint">{NOT_OBSERVED_NOTE}</p>
      {skill.shadowedBy.map((shadow) => (
        <p key={`${shadow.agent}:${shadow.path}`} className="skills-note">
          {shadowText(shadow)}
        </p>
      ))}
      {skill.errors.length > 0 && <Diagnostics label="Errors" tone="bad" items={skill.errors} />}
      {skill.warnings.length > 0 && <Diagnostics label="Warnings" tone="warn" items={skill.warnings} />}
      {skill.installed !== null && <p className="skills-meta">Installed from {sourceText(skill.installed)}.</p>}
    </li>
  );
}

function Diagnostics({ label, tone, items }: { label: string; tone: "bad" | "warn"; items: SkillDiagnostic[] }) {
  return (
    <div>
      <Pill tone={tone}>{label}</Pill>
      <ul className="skills-diagnostics" aria-label={label}>
        {items.map((item, index) => (
          <li key={`${item.code}:${index}`}>{item.message}</li>
        ))}
      </ul>
    </div>
  );
}
