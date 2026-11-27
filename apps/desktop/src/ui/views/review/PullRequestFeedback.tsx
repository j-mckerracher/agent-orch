// Pull request feedback (DPES-852) in the Review view: the change requests, conversation comments and unresolved review
// threads the daemon last read for each delivered pull request. Read only. Remote text (reviewers, bodies, paths, gh's
// messages) is shown as plain text; a link is made only for an https URL.
import type { PullFeedbackComment, PullFeedbackFault, PullFeedbackItem, PullFeedbackThread } from "../../../sources/surfaces/types";
import { Pill } from "../../theme";
import { plainRemote } from "./pullsModel";
import { usePullFeedback } from "./usePullFeedback";

/** Longest review body shown before the cut. */
const EXCERPT_CHARS = 280;

const REVIEW_STATE = { changes_requested: "Changes requested", commented: "Commented" } as const;

export function faultText(fault: PullFeedbackFault): string {
  switch (fault.kind) {
    case "not_installed":
      return "GitHub CLI (gh) is not installed on this machine. Install gh; the daemon reads review feedback through it.";
    case "not_authenticated":
      return 'gh is not signed in to github.com. Run "gh auth login" on this machine.';
    case "forbidden":
      return "gh's sign-in cannot read this pull request. It needs read access to the repository.";
    case "rate_limited":
      return fault.resetAtMs === null
        ? "GitHub rate limit reached. Retrying later."
        : `GitHub rate limit reached. Retrying after ${new Date(fault.resetAtMs).toLocaleString()}.`;
    case "other":
      return fault.message;
  }
}

/** The URL as an href, only when it is https: remote text must never become a `javascript:` or other scheme. */
function safeHref(url: string | null): string | null {
  if (url === null) return null;
  try {
    return new URL(url).protocol === "https:" ? url : null;
  } catch {
    return null;
  }
}

function timeText(iso: string): string {
  const parsed = Date.parse(iso);
  return Number.isFinite(parsed) ? new Date(parsed).toLocaleString() : "Time unavailable";
}

function Link({ url, label }: { url: string | null; label: string }) {
  const href = safeHref(url);
  return href === null ? null : (
    <a href={href} target="_blank" rel="noopener noreferrer">
      {label}
    </a>
  );
}

function CommentLine({ comment, fresh, dated, label }: { comment: PullFeedbackComment; fresh: boolean; dated: boolean; label: string }) {
  return (
    <li className="rf-entry">
      <p className="rf-line">
        <span>{comment.author ?? "unknown author"}</span>
        {dated && <span>· {timeText(comment.createdAt)}</span>}
        {fresh && <Pill tone="info">New</Pill>}
      </p>
      <p className="rf-body">{comment.body}</p>
      <Link url={comment.url} label={label} />
    </li>
  );
}

function ThreadLine({ thread, fresh }: { thread: PullFeedbackThread; fresh: Set<string> }) {
  const place = thread.line === null ? thread.path : `${thread.path}:${thread.line}`;
  const isNew = fresh.has(`thread:${thread.id}`) || thread.comments.some((comment) => fresh.has(`thread_comment:${comment.id}`));
  return (
    <li className="rf-entry">
      <p className="rf-line">
        <code>{place}</code>
        {thread.isOutdated && <Pill tone="neutral">outdated</Pill>}
        {isNew && <Pill tone="info">New</Pill>}
        <Link url={thread.url} label="Open thread" />
      </p>
      <ul className="rf-list">
        {thread.comments.map((comment) => (
          <CommentLine key={comment.id} comment={comment} fresh={false} dated={false} label="Open comment" />
        ))}
      </ul>
    </li>
  );
}

function FeedbackBlock({ item }: { item: PullFeedbackItem }) {
  const { feedback, fault } = item;
  const fresh = new Set(item.newKeys);
  const title = `PR #${item.number}`;
  const href = safeHref(item.url);
  const nothing = fault === null && feedback.reviews.length === 0 && feedback.comments.length === 0 && feedback.threads.length === 0;
  return (
    <div className="rf-item">
      <h3>
        {href === null ? title : <a href={href} target="_blank" rel="noopener noreferrer">{title}</a>}
      </h3>
      {fault !== null && <p role="alert" className="rf-fault">{faultText(fault)}</p>}
      {feedback.reviews.length > 0 && (
        <section aria-label="Change requests">
          <h4>Change requests</h4>
          <ul className="rf-list">
            {feedback.reviews.map((review) => (
              <li key={review.id} className="rf-entry">
                <p className="rf-line">
                  <span>{review.reviewer ?? "unknown reviewer"}</span>
                  <span>· {REVIEW_STATE[review.state]}</span>
                  {fresh.has(`review:${review.id}`) && <Pill tone="info">New</Pill>}
                  <Link url={review.url} label="Open review" />
                </p>
                {review.body !== "" && <p className="rf-body">{plainRemote(review.body, EXCERPT_CHARS)}</p>}
              </li>
            ))}
          </ul>
        </section>
      )}
      {feedback.comments.length > 0 && (
        <section aria-label="Comments">
          <h4>Comments</h4>
          <ul className="rf-list">
            {feedback.comments.map((comment) => (
              <CommentLine key={comment.id} comment={comment} fresh={fresh.has(`comment:${comment.id}`)} dated label="Open comment" />
            ))}
          </ul>
        </section>
      )}
      {feedback.threads.length > 0 && (
        <section aria-label="Unresolved threads">
          <h4>Unresolved threads</h4>
          <ul className="rf-list">
            {feedback.threads.map((thread) => (
              <ThreadLine key={thread.id} thread={thread} fresh={fresh} />
            ))}
          </ul>
        </section>
      )}
      {!feedback.complete && <p className="rq-note">Some feedback was not read (limits reached); the list is partial.</p>}
      {nothing && <p className="rq-note">No review feedback on this pull request.</p>}
    </div>
  );
}

export function PullRequestFeedback({ projectId }: { projectId?: string | null }) {
  const model = usePullFeedback();
  if (!model.supported) return null;
  const { loading, unavailable } = model;
  // Both null ("All projects" in the queue) and undefined (no route scope) show every project's feedback.
  const items = projectId == null ? model.items : model.items.filter((item) => item.projectId === projectId);
  return (
    <section className="rf" aria-labelledby="rf-heading">
      <h2 id="rf-heading">Pull request feedback</h2>
      {unavailable !== null && <p role="alert">Pull request feedback is not available: {unavailable}</p>}
      {loading && items.length === 0 && <p role="status">Loading pull request feedback…</p>}
      {!loading && unavailable === null && items.length === 0 && <p className="rq-note">No pull request feedback yet.</p>}
      {items.map((item) => (
        <FeedbackBlock key={item.taskId} item={item} />
      ))}
    </section>
  );
}
