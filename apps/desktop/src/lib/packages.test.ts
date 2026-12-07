import { describe, expect, it } from "vitest";
import { namesFromPackages, packageNames, packageProblem, packagesFromNames } from "./packages";

describe("job packages", () => {
  it("reads a typed list", () => {
    expect(packageNames("pandas, numpy==2.1.3\nscikit-learn  ")).toEqual(["pandas", "numpy==2.1.3", "scikit-learn"]);
    expect(packageNames("  ")).toEqual([]);
  });

  it("makes Python requirements and a Node.js package.json", () => {
    expect(packagesFromNames("python", ["pandas", "numpy==2.1.3"])).toEqual({ kind: "python", manifest: "pandas\nnumpy==2.1.3\n" });
    const node = packagesFromNames("node", ["ms@2.1.3", "@scope/pkg@^1", "dayjs"])!;
    expect(JSON.parse(node.manifest).dependencies).toEqual({ ms: "2.1.3", "@scope/pkg": "^1", dayjs: "latest" });
    expect(packagesFromNames("python", [])).toBeNull();
  });

  it("shows a rerun's packages as names again", () => {
    expect(namesFromPackages({ kind: "python", manifest: "# data\npandas  # tables\nnumpy==2.1.3\n" })).toBe("pandas\nnumpy==2.1.3");
    expect(namesFromPackages(packagesFromNames("node", ["ms@2.1.3", "dayjs"]))).toBe("ms@2.1.3\ndayjs");
    expect(namesFromPackages(null)).toBe("");
  });

  it("refuses options, URLs and paths before submitting", () => {
    for (const bad of ["-r other.txt", "git+https://github.com/a/b", "./local", "/abs"]) {
      expect(packageProblem("python", [bad])).toMatch(/only package names/);
    }
    expect(packageProblem("node", ["ms@2.1.3"])).toBeNull();
  });
});
