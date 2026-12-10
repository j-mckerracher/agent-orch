import { useState } from "react";
import { ActionStatus, useAction } from "../../action";
import { useServices, useSurface } from "../../services";
import { Button } from "../../theme";
import { Notice } from "../../widgets";
import { useRetained } from "./useRetained";

export function CloudFirstSwitch({ canChange }: { canChange: boolean }) {
  const { surfaces: { settings } } = useServices();
  const action = useAction();
  const [revision, setRevision] = useState(0);
  const loaded = useSurface(() => settings.get(), `workspace-cloud-first#${revision}`, settings.provenance);
  const current = useRetained(loaded.status === "ok" ? loaded : { status: "loading" }, "workspace-cloud-first");
  const enabled = current.status === "ok" ? current.data.cloudFirst : undefined;
  if (loaded.status === "ok" && enabled === undefined) return null;
  const busy = action.pending || loaded.status === "loading";
  const blocked = !canChange || busy || loaded.status !== "ok";

  const toggle = () => {
    if (blocked || enabled === undefined) return;
    void action.run("Saving…", async () => {
      const receipt = await settings.setGroups({ cloudFirst: !enabled });
      setRevision((value) => value + 1);
      return receipt.simulated
        ? { kind: "fixture", text: "Preview only. No setting was saved." }
        : { kind: "saved", text: "Dispatch preference saved." };
    });
  };

  return (
    <>
      {enabled !== undefined && (
        <button
          className="ws-chip-button"
          type="button"
          role="switch"
          aria-label="Try cloud first"
          aria-checked={enabled}
          disabled={!canChange}
          aria-busy={busy || undefined}
          aria-disabled={blocked || undefined}
          title="Try cloud agents for eligible orchestrator tasks before using local agents. Applies to all conversations."
          onClick={toggle}
        >
          Cloud first: {enabled ? "On" : "Off"}
        </button>
      )}
      {loaded.status !== "ok" && loaded.status !== "loading" && (
        <Notice tone="bad" role="alert">
          Could not read cloud first. {loaded.reason}{" "}
          <Button variant="quiet" onClick={() => setRevision((value) => value + 1)}>Retry cloud first</Button>
        </Notice>
      )}
      <ActionStatus action={action} />
    </>
  );
}
