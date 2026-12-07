/** The Add tab: a local folder or a git URL is staged, reviewed in full, and installed only after the person confirms. */
import { useEffect, useId, useRef, useState, type FormEvent } from "react";
import { asDaemonError } from "../../../daemon/errors";
import type { SkillDiagnostic, SkillRoot, SkillStage } from "../../../sources/surfaces/types";
import { useServices } from "../../services";
import { Badge, Button, Pill } from "../../theme";
import { Notice, failureText } from "../../widgets";
import {
  buildSource,
  fileOrder,
  installBlockReason,
  isBlockingError,
  isDefaultInstallTarget,
  sourceLabel,
  targetReach,
  type SourceFields,
} from "./skillsModel";

const EMPTY_FIELDS: SourceFields = { kind: "folder", folder: "", url: "", ref: "", subpath: "" };

type Busy = "review" | "install" | "cancel" | null;

export function AddSkill({
  roots,
  locked,
  onInstalled,
}: {
  roots: SkillRoot[];
  locked: boolean;
  onInstalled: () => void;
}) {
  const { surfaces } = useServices();
  const source = surfaces.skills;
  const installRoots = roots.filter((root) => root.installTarget);
  const kindName = useId();
  const [fields, setFields] = useState<SourceFields>(EMPTY_FIELDS);
  const [targets, setTargets] = useState<string[]>(() =>
    installRoots.filter(isDefaultInstallTarget).map((root) => root.id),
  );
  const [review, setReview] = useState<{ stage: SkillStage; from: string } | null>(null);
  const [replace, setReplace] = useState(false);
  const [busy, setBusy] = useState<Busy>(null);
  const [announcement, setAnnouncement] = useState<{ kind: "ok" | "bad"; text: string } | null>(null);
  const staged = useRef<string | null>(null);
  const mounted = useRef(false);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      // A stage still open when the tab goes away is dropped now, not left to expire.
      if (staged.current !== null) void source.discard(staged.current).catch(() => undefined);
    };
  }, [source]);

  const built = buildSource(fields);
  let formReason: string | null = null;
  if (built === null) formReason = fields.kind === "folder" ? "Enter the path of a folder." : "Enter the git URL.";
  else if (targets.length === 0) formReason = "Choose at least one folder to install into.";
  // The approver notice above the tabs explains a lock, so the form does not repeat it.
  const blocked = locked || formReason !== null;
  // Once reviewed, the source and folders stay fixed until Cancel, so Install installs what was reviewed.
  const reviewing = review !== null;

  const reviewSource = async () => {
    if (built === null || blocked || busy !== null) return;
    setBusy("review");
    setAnnouncement(null);
    const previous = staged.current;
    staged.current = null;
    setReview(null);
    // A superseded stage expires on its own, so a failed discard of it is not worth reporting.
    if (previous !== null) await source.discard(previous).catch(() => undefined);
    try {
      const receipt = await source.stage(built, targets);
      if (!mounted.current) {
        // The tab was left while the daemon staged the copy, so no review will install it.
        void source.discard(receipt.stage.stageId).catch(() => undefined);
        return;
      }
      staged.current = receipt.stage.stageId;
      setReplace(false);
      setReview({ stage: receipt.stage, from: sourceLabel(built) });
    } catch (error) {
      setAnnouncement({ kind: "bad", text: failureText("Review", asDaemonError(error)) });
    } finally {
      setBusy(null);
    }
  };

  const cancel = async () => {
    if (review === null) return;
    const stageId = review.stage.stageId;
    setBusy("cancel");
    try {
      await source.discard(stageId);
      setAnnouncement({ kind: "ok", text: "Review cancelled. Nothing was installed." });
    } catch (error) {
      setAnnouncement({ kind: "bad", text: failureText("Cancelling the review", asDaemonError(error)) });
    } finally {
      staged.current = null;
      setReview(null);
      setBusy(null);
    }
  };

  const install = async () => {
    if (review === null || installBlockReason(review.stage, replace) !== null || busy !== null) return;
    setBusy("install");
    setAnnouncement(null);
    try {
      const receipt = await source.install(review.stage.stageId, replace);
      staged.current = null;
      setReview(null);
      setAnnouncement({
        kind: "ok",
        text: receipt.simulated ? (receipt.notice ?? "") : `Installed ${review.stage.name ?? "the skill"}.`,
      });
      onInstalled();
    } catch (error) {
      setAnnouncement({ kind: "bad", text: failureText("Install", asDaemonError(error)) });
    } finally {
      setBusy(null);
    }
  };

  const onSubmit = (event: FormEvent) => {
    event.preventDefault();
    void reviewSource();
  };

  return (
    <div className="skills-add">
      <form className="skills-form" noValidate onSubmit={onSubmit}>
        <fieldset disabled={locked || busy !== null || reviewing}>
          <legend>Source</legend>
          <label className="skills-choice">
            <input
              type="radio"
              name={kindName}
              value="folder"
              checked={fields.kind === "folder"}
              onChange={() => setFields({ ...fields, kind: "folder" })}
            />
            Local folder
          </label>
          <label className="skills-choice">
            <input
              type="radio"
              name={kindName}
              value="git"
              checked={fields.kind === "git"}
              onChange={() => setFields({ ...fields, kind: "git" })}
            />
            Git repository
          </label>
          {fields.kind === "folder" ? (
            <label className="skills-field">
              Folder path
              <input
                type="text"
                value={fields.folder}
                placeholder="/Users/you/skills/my-skill"
                autoComplete="off"
                onChange={(event) => setFields({ ...fields, folder: event.target.value })}
              />
            </label>
          ) : (
            <>
              <label className="skills-field">
                Git URL
                <input
                  type="text"
                  value={fields.url}
                  placeholder="https://github.com/owner/repo.git"
                  autoComplete="off"
                  onChange={(event) => setFields({ ...fields, url: event.target.value })}
                />
              </label>
              <label className="skills-field">
                Ref, optional
                <input
                  type="text"
                  value={fields.ref}
                  placeholder="main, a tag or a commit"
                  autoComplete="off"
                  onChange={(event) => setFields({ ...fields, ref: event.target.value })}
                />
              </label>
              <label className="skills-field">
                Subfolder, optional
                <input
                  type="text"
                  value={fields.subpath}
                  placeholder="skills/my-skill"
                  autoComplete="off"
                  onChange={(event) => setFields({ ...fields, subpath: event.target.value })}
                />
              </label>
            </>
          )}
        </fieldset>
        <fieldset disabled={locked || busy !== null || reviewing}>
          <legend>Install to</legend>
          {installRoots.map((root) => (
            <div key={root.id} className="skills-field">
              <label className="skills-choice">
                <input
                  type="checkbox"
                  checked={targets.includes(root.id)}
                  onChange={() =>
                    setTargets((current) =>
                      current.includes(root.id) ? current.filter((id) => id !== root.id) : [...current, root.id],
                    )
                  }
                />
                <span>
                  {root.label} <code>{root.path}</code>
                </span>
              </label>
              {targetReach(root) !== "" && <p className="skills-hint">{targetReach(root)}</p>}
            </div>
          ))}
        </fieldset>
        {reviewing && <p className="skills-hint">Cancel the review to change the source or the folders.</p>}
        <div className="skills-actions">
          <Button type="submit" variant="primary" disabled={blocked || busy !== null} pending={busy === "review"}>
            Review
          </Button>
        </div>
        {formReason !== null && <p className="skills-reason">{formReason}</p>}
      </form>
      {review !== null && (
        <StageReview
          stage={review.stage}
          from={review.from}
          replace={replace}
          locked={locked}
          busy={busy}
          onReplace={setReplace}
          onCancel={() => void cancel()}
          onInstall={() => void install()}
        />
      )}
      {announcement !== null &&
        (announcement.kind === "ok" ? (
          <p role="status">{announcement.text}</p>
        ) : (
          <Notice tone="bad" role="alert">
            {announcement.text}
          </Notice>
        ))}
    </div>
  );
}

function StageReview({
  stage,
  from,
  replace,
  locked,
  busy,
  onReplace,
  onCancel,
  onInstall,
}: {
  stage: SkillStage;
  from: string;
  replace: boolean;
  locked: boolean;
  busy: Busy;
  onReplace: (value: boolean) => void;
  onCancel: () => void;
  onInstall: () => void;
}) {
  const reason = installBlockReason(stage, replace);
  return (
    <section className="skills-review" aria-label="Review" data-testid="skills-review">
      <h3>Review {stage.name ?? "this skill"}</h3>
      <p className="skills-meta">From {from}</p>
      {stage.commit !== null && <p className="skills-meta">Commit {stage.commit}</p>}
      <p>{stage.description ?? "No description."}</p>
      {stage.errors.length > 0 && (
        <Findings label="Errors" tone="bad" items={stage.errors} blocking={isBlockingError} />
      )}
      {stage.warnings.length > 0 && <Findings label="Warnings" tone="warn" items={stage.warnings} />}
      {stage.conflicts.length > 0 && (
        <div className="skills-field">
          <Notice tone="warn">
            A skill with this name is already installed at {stage.conflicts.map((conflict) => conflict.path).join(", ")}.
          </Notice>
          <label className="skills-choice">
            <input type="checkbox" checked={replace} onChange={(event) => onReplace(event.target.checked)} />
            Replace the existing skill
          </label>
        </div>
      )}
      <div className="skills-files">
        <h4>Files</h4>
        {fileOrder(stage.files).map((file) => (
          <article key={file.path} className="skills-file" aria-label={file.path}>
            <div className="skills-row-head">
              <code>{file.path}</code>
              <span className="skills-meta">{file.bytes} bytes</span>
              {file.executable && <Badge tone="warn">Executable</Badge>}
            </div>
            {file.text === null ? (
              <p className="skills-hint">Not shown as text: the file is not UTF-8 or is larger than 64 KiB.</p>
            ) : (
              <pre className="skills-file-text">{file.text}</pre>
            )}
          </article>
        ))}
      </div>
      <div className="skills-actions">
        <Button onClick={onCancel} pending={busy === "cancel"} disabled={busy === "review" || busy === "install"}>
          Cancel
        </Button>
        <Button variant="primary" disabled={locked || reason !== null || busy !== null} pending={busy === "install"} onClick={onInstall}>
          Install
        </Button>
      </div>
      {reason !== null && <p className="skills-reason">{reason}</p>}
    </section>
  );
}

function Findings({
  label,
  tone,
  items,
  blocking,
}: {
  label: string;
  tone: "bad" | "warn";
  items: SkillDiagnostic[];
  /** Without this, no item is labelled as blocking: only errors block an install. */
  blocking?: (item: SkillDiagnostic) => boolean;
}) {
  return (
    <div>
      <Pill tone={tone}>{label}</Pill>
      <ul className="skills-diagnostics" aria-label={label}>
        {items.map((item, index) => (
          <li key={`${item.code}:${index}`}>
            {item.message}{" "}
            <span className="skills-meta">
              {blocking !== undefined && blocking(item) ? "Blocks the install." : "Does not block the install."}
            </span>
          </li>
        ))}
      </ul>
    </div>
  );
}
