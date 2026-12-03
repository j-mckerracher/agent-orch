import { describe, expect, it } from "vitest";
import { repositoryPathProblem } from "./repositoryPath";

describe("repositoryPathProblem", () => {
  it.each([
    "https://github.com/mc-innersource/motif-mcao",
    "http://github.com/mc-innersource/motif-mcao.git",
    "ssh://git@github.com/mc-innersource/motif-mcao.git",
    "git@github.com:mc-innersource/motif-mcao.git",
  ])("tells a person who typed the web address %s to give a folder instead", (url) => {
    expect(repositoryPathProblem(url)).toMatch(/^That is a web address\./);
  });

  it.each(["repo", "relative/repo", "~/repo", "./repo"])("asks for a full folder path instead of %s", (path) => {
    expect(repositoryPathProblem(path)).toMatch(/^Enter the full path to the repository's folder on this computer\./);
  });

  it.each(["/work/repo", "C:\\work\\repo", "c:/work/repo", "C://work/repo", "\\\\server\\share\\repo"])("accepts the folder path %s", (path) => {
    expect(repositoryPathProblem(path)).toBeNull();
  });
});
