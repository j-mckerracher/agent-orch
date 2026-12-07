/**
 * The prompt a queued task shows while overflow waits for the owner's GitHub connection (DPES-1292). The sentence and the
 * action are text in the DOM. The action opens Settings > Cloud, where the GitHub account card connects the account.
 */
import { GITHUB_CONNECT_LABEL, githubWaitLine } from "./githubWaitCopy";
import { useServices } from "./services";
import { Button } from "./theme";

export function GitHubWaitNote({ code }: { code: string }) {
  const { router } = useServices();
  return (
    <div className="placement-note" data-testid="github-wait-note">
      <div className="muted">{githubWaitLine(code)}</div>
      <Button
        variant="quiet"
        onClick={() => router.navigate({ name: "global", view: "settings", settingsPage: "cloud" })}
      >
        {GITHUB_CONNECT_LABEL}
      </Button>
    </div>
  );
}
