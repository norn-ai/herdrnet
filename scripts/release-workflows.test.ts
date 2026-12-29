import { describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { join } from "node:path";

const load = (name: string): any =>
  Bun.YAML.parse(readFileSync(new URL(`../.github/workflows/${name}.yml`, import.meta.url), "utf8"));
const preview = load("preview");
const release = load("release");
const adminGate = release.jobs["validate-release-source"].steps[0];

describe("official publishing workflow boundaries", () => {
  test("publishing is tag-only while normal PR CI remains enabled", () => {
    expect(preview.on).toEqual({ push: { tags: ["preview-*"] } });
    expect(release.on).toEqual({ push: { tags: ["v*"] } });
    expect(load("ci").on.pull_request).toBeDefined();
  });

  test("preview checks do not require a workstation Windows SDK", () => {
    const checks = preview.jobs.preflight.steps.find((step: any) => step.name === "Run checks");
    expect(checks.run.trim().split("\n")).toEqual(["just ci", "just docs-contract-test"]);
    expect(preview.jobs.build.strategy.matrix.include).toContainEqual({
      target: "x86_64-pc-windows-msvc",
      os: "windows-latest",
      name: "herdr-windows-x86_64.zip",
    });
    expect(preview.jobs.publish.needs).toContain("build");
  });

  test("each publishing job rechecks both actors before using credentials", () => {
    for (const [workflow, names] of [
      [preview, ["preflight", "publish"]],
      [release, ["validate-release-source", "release", "update-nix-package", "close-released-issues", "update-latest-json"]],
    ] as const) {
      for (const name of names) {
        const job = workflow.jobs[name];
        expect(job.if).toContain("github.event_name == 'push'");
        expect(job.if).toContain("startsWith(github.ref, 'refs/tags/");
        expect(job.steps[0]).toEqual(adminGate);
      }
    }
    expect(adminGate.run).toContain('"$GITHUB_ACTOR" "$GITHUB_TRIGGERING_ACTOR"');
    expect(adminGate.env.GH_TOKEN).toBe("${{ github.token }}");
    expect(adminGate.run).not.toContain("ogulcancelik");
  });

  test("release arguments are not interpolated into executable shell text", () => {
    const input = `untrusted'\"$(echo unexpected-command)`;
    for (const args of [
      ["preview", input],
      ["release-prepare", input, input],
      ["release-publish", input, input],
      ["release", input, input],
    ]) {
      const result = spawnSync("just", ["--dry-run", ...args], { encoding: "utf8" });
      expect(result.status).toBe(0);
      expect(result.stdout + result.stderr).not.toContain(input);
      expect(result.stdout + result.stderr).not.toContain("unexpected-command");
    }
  });

  test.skipIf(process.platform === "win32")("admin gate permits admins and fails closed for other roles or API errors", () => {
    const dir = mkdtempSync("/var/tmp/herdr-admin-gate-");
    try {
      writeFileSync(join(dir, "gh"), `#!/bin/sh
case "$2" in
  */collaborators/admin-*/permission) echo admin ;;
  */collaborators/maintainer/permission) echo maintain ;;
  */collaborators/writer/permission) echo write ;;
  *) exit 1 ;;
esac
`, { mode: 0o755 });
      for (const [actor, trigger, succeeds] of [
        ["admin-one", "admin-two", true],
        ["writer", "admin-two", false],
        ["admin-one", "writer", false],
        ["admin-one", "maintainer", false],
        ["admin-one", "api-error", false],
      ] as const) {
        const result = spawnSync("bash", ["-c", adminGate.run], {
          env: { ...process.env, PATH: `${dir}:${process.env.PATH}`, GITHUB_REPOSITORY: "example/test", GITHUB_ACTOR: actor, GITHUB_TRIGGERING_ACTOR: trigger },
          encoding: "utf8",
        });
        expect(result.status === 0).toBe(succeeds);
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("fork validation", () => {
  const upstream = "github.repository == 'herdrdev/herdr'";

  test("only upstream validates its website tags, installers and Nix packaging", () => {
    const steps = load("distribution").jobs.validate.steps;
    expect(steps.find((s: any) => s.run?.includes("versions.mjs check")).if).toBe(upstream);
    expect(steps.find((s: any) => s.run?.includes("--require-published")).if).toBeUndefined();
    expect(load("windows-arm64").jobs.installer.if).toBe(upstream);
    expect(load("nix").jobs["flake-check"].if).toBe(upstream);
    expect(load("build-artifacts-manual").jobs["build-windows"].if).toContain(upstream);
  });

  test("the fork checks both Unix platforms and leaves Windows to upstream", () => {
    const jobs = load("ci").jobs;
    expect(jobs["windows-conpty-package"].if).toBe(upstream);
    expect(jobs.check.strategy.matrix.os).toContain(upstream);
    expect(jobs.check.strategy.matrix.os).toContain('["ubuntu-latest","macos-latest"]');
  });
});

test("only tested pushes to the fork release branch can publish", () => {
  const workflow = load("fork-release");
  expect(workflow.on).toEqual({ push: { branches: ["main"] } });
  expect(workflow.permissions).toEqual({ contents: "read" });
  const { check, build, publish } = workflow.jobs;
  expect(check.if).toBe("github.repository == 'norn-ai/herdrnet'");
  expect(check.permissions).toEqual({ actions: "read" });
  expect(build.needs).toBe("check");
  expect(build.strategy.matrix.include.map((entry: any) => entry.target)).toEqual([
    "x86_64-unknown-linux-gnu", "aarch64-apple-darwin",
  ]);
  expect(publish.needs).toBe("build");
  expect(publish.permissions).toEqual({ contents: "write" });
  for (const step of [...build.steps, ...publish.steps]) {
    if (step.uses) expect(step.uses).toMatch(/@[0-9a-f]{40}$/);
  }
});

test.skipIf(process.platform === "win32")("a release needs a successful CI run of the same commit on master", () => {
  const step = load("fork-release").jobs.check.steps.at(-1).run;
  const sha = "abc123456789".repeat(3) + "abcd";
  const run = (passed: string) => spawnSync("bash", ["-c", `
    set -eu
    gh() { printf '%s\\n' "$@" >&2; echo "$PASSED"; }
    ${step}`], {
    encoding: "utf8",
    env: { GITHUB_SHA: sha, GITHUB_REPOSITORY: "example/test", PASSED: passed },
  });
  expect(run("0").status).not.toBe(0);
  const passed = run("1");
  expect(passed.status).toBe(0);
  expect(passed.stderr).toContain(
    `repos/example/test/actions/workflows/ci.yml/runs?head_sha=${sha}&branch=master&event=push&status=success\n`,
  );
});

test.skipIf(process.platform === "win32")("a release never reuses an existing tag", () => {
  const publish = load("fork-release").jobs.publish.steps.at(-1).run;
  const sha = "abc123456789".repeat(3) + "abcd";
  const script = `
    set -eu
    gh() {
      if [[ "$1" == api ]]; then echo "$MATCHES"; return; fi
      printf '%s\\n' "$@"
    }
    ${publish}`;
  const run = (matches: string) => spawnSync("bash", ["-c", script], {
    encoding: "utf8",
    env: { GITHUB_SHA: sha, GITHUB_REPOSITORY: "example/test", MATCHES: matches },
  });
  const existing = run("1");
  expect(existing.status).not.toBe(0);
  expect(existing.stdout).not.toContain("create");
  const fresh = run("0");
  expect(fresh.status).toBe(0);
  expect(fresh.stdout).toContain(`create\nherdr-abc123456789\n--target\n${sha}\n`);
  for (const name of ["herdr-linux-x86_64", "herdr-macos-aarch64", "release.json"]) {
    expect(fresh.stdout).toContain(`dist/${name}\ndist/${name}.sha256\n`);
  }
});

test("Unix CI reports nextest failures separately from the test steps", () => {
  const steps = load("ci").jobs.check.steps;
  const setup = steps.findIndex((step: any) => step.id === "nextest_reports");
  const report = steps.findIndex((step: any) => step.name === "Annotate nextest failures");
  expect(setup).toBeGreaterThanOrEqual(0);
  expect(steps[setup].if).toBe("runner.os != 'Windows'");
  expect(steps[setup].run).toContain("NEXTEST_PROFILE=ci");
  for (const name of ["Run Linux tests", "Run macOS checks", "Check scalar libghostty with runtime safety"]) {
    const index = steps.findIndex((step: any) => step.name === name);
    expect(index).toBeGreaterThan(setup);
    expect(index).toBeLessThan(report);
    expect(steps[index]["continue-on-error"]).toBeUndefined();
  }
  expect(steps[report].if).toBe("failure() && steps.nextest_reports.outcome == 'success'");
  expect(steps[report].run).toBe("python3 scripts/annotate_nextest.py");
});
