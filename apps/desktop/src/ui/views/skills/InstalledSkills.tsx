/** The Installed tab: search, the skills grouped by the folder they load from, Uninstall behind a confirmation, and the install history. */
import { useState } from "react";
import { asDaemonError } from "../../../daemon/errors";
import type {
  SkillDiagnostic,
  SkillEntry,
  SkillHistoryRow,
  SkillRoot,
  SkillsSnapshot,
} from "../../../sources/surfaces/types";
import { Dialog } from "../../Dialog";
import { useServices } from "../../services";
import { Button, Pill } from "../../theme";
import { Notice, failureText } from "../../widgets";
import {
  NOT_OBSERVED_NOTE,
  countText,
  folderName,
  groupByRoot,
  historyText,
  loadLines,
  shadowText,
  sourceText,
  tokensText,
  type RootGroup,
} from "./skillsModel";

interface Announcement {
  kind: "ok" | "bad";
  text: string;
}

/** A skill waiting for its uninstall confirmation: the folder its install audit row names, and where that folder is. */
interface PendingUninstall {
  skill: SkillEntry;
  folder: string;
  path: string;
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
  const [pending, setPending] = useState<PendingUninstall | null>(null);
  const [busy, setBusy] = useState(false);
  const [announcement, setAnnouncement] = useState<Announcement | null>(null);
  const groups = groupByRoot(snapshot, query);

  // The folder the install audit row names is what uninstall removes. The SKILL.md's name can differ from it.
  const askUninstall = (skill: SkillEntry, install: SkillHistoryRow) =>
    setPending({ skill, folder: folderName(install.path), path: install.path });

  const uninstall = async ({ skill, folder }: PendingUninstall) => {
    setBusy(true);
    setAnnouncement(null);
    try {
      const receipt = await surfaces.skills.uninstall(skill.rootId, folder);
      setAnnouncement({ kind: "ok", text: receipt.simulated ? (receipt.notice ?? "") : `Uninstalled ${folder}.` });
      onChanged();
    } catch (error) {
      setAnnouncement({ kind: "bad", text: failureText(`Uninstalling ${folder}`, asDaemonError(error)) });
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
          <RootSection key={group.root.id} group={group} locked={locked} onUninstall={askUninstall} />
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
          title={`Uninstall ${pending.folder}?`}
          onClose={() => setPending(null)}
          footer={
            <>
              <Button onClick={() => setPending(null)} disabled={busy}>
                Cancel
              </Button>
              <Button variant="danger" data-dialog-default pending={busy} onClick={() => void uninstall(pending)}>
                Uninstall
              </Button>
            </>
          }
        >
          <p>This removes the folder {pending.path}. Other skills and the install history stay as they are.</p>
          {pending.skill.name !== pending.folder && (
            <p>
              The SKILL.md names the skill {pending.skill.name}, but only the folder {pending.folder} is removed.
            </p>
          )}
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
  onUninstall: (skill: SkillEntry, install: SkillHistoryRow) => void;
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
              root={root}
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
  root,
  locked,
  onUninstall,
}: {
  skill: SkillEntry;
  root: SkillRoot;
  locked: boolean;
  onUninstall: (skill: SkillEntry, install: SkillHistoryRow) => void;
}) {
  const install = skill.installed?.event === "install" ? skill.installed : null;
  const lines = loadLines(skill, root);
  return (
    <li className="skills-row" aria-label={skill.name}>
      <div className="skills-row-head">
        <span className="skills-name">{skill.name}</span>
        {root.installTarget && install !== null && (
          <Button
            aria-label={`Uninstall ${folderName(install.path)}`}
            disabled={locked}
            onClick={() => onUninstall(skill, install)}
          >
            Uninstall
          </Button>
        )}
      </div>
      <p>{skill.description ?? "No description: its SKILL.md has none that can be read."}</p>
      <p className="skills-meta">{tokensText(skill.descriptionTokens)}</p>
      {lines.length > 0 && (
        <ul className="skills-loads" aria-label={`Loads for ${skill.name}`}>
          {lines.map((line) => (
            <li key={line}>{line}</li>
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
