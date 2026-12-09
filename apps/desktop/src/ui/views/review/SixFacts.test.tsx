import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { approval, evidenceFor } from "../../../review/testing";
import { deriveFacts, SixFacts } from "./SixFacts";

afterEach(cleanup);

describe("automated checks fact", () => {
  it.each([
    ["not_run", 0, "Not run"],
    ["not_run", 1, "Not run"],
    ["passed", 0, "Not run"],
    ["passed", 1, "Passed"],
    ["passed", null, "Outcome unknown"],
    ["failed", 0, "Failed"],
    ["unknown", 0, "Outcome unknown"],
  ] as const)("shows %s with %s executed commands as %s", (outcome, commandsRun, expected) => {
    const a = approval();
    const e = evidenceFor(a);
    e.verification = { ...e.verification, outcome, commandsRun };
    render(<SixFacts facts={deriveFacts({ approval: a, task: null, delivery: undefined, evidence: { state: "available", evidence: e } })} />);
    const fact = screen.getByText("Automated checks").closest("li")!;
    expect(within(fact).getByText(expected)).toBeTruthy();
  });
});
