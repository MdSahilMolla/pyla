#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { z } from "zod";

const binary = process.env.PYLA_BIN || "pyla";
const timeout = Number(process.env.PYLA_MCP_TIMEOUT_MS || 120000);

function invoke(args) {
  const result = spawnSync(binary, [...args, "--json"], {
    encoding: "utf8",
    timeout,
    maxBuffer: 10 * 1024 * 1024,
    env: process.env,
  });
  if (result.error) throw new Error(`PYLA execution failed: ${result.error.message}`);
  if (result.status !== 0) {
    throw new Error(result.stderr?.trim() || `PYLA exited with status ${result.status}`);
  }
  try {
    return JSON.parse(result.stdout);
  } catch (error) {
    throw new Error(`PYLA returned invalid JSON: ${error.message}`);
  }
}

function textResult(value) {
  return { content: [{ type: "text", text: JSON.stringify(value, null, 2) }] };
}

const server = new McpServer({
  name: "pyla",
  version: "0.1.0",
});

server.registerTool(
  "pyla_analyze",
  {
    description: "Analyze a codebase with PYLA. Read-only and deterministic.",
    inputSchema: { path: z.string().describe("Project or file path") },
  },
  async ({ path }) => textResult(invoke(["analyze", path])),
);

server.registerTool(
  "pyla_migrate",
  {
    description: "Create a migration plan or isolated output artifacts. Never overwrites the source tree.",
    inputSchema: {
      path: z.string(),
      to: z.enum(["rust", "python", "cpp"]),
      output: z.string().optional().describe("Separate output directory; omit for planning only"),
      dryRun: z.boolean().optional().describe("With output: list files that would be created, write nothing"),
    },
  },
  async ({ path, to, output, dryRun }) => {
    const args = ["migrate", path, "--to", to];
    if (output) args.push("--output", output);
    if (output && dryRun) args.push("--dry-run");
    return textResult(invoke(args));
  },
);

server.registerTool(
  "pyla_validate",
  {
    description: "Validate a project with its native toolchain. Run in a trusted or sandboxed worktree.",
    inputSchema: {
      path: z.string(),
      language: z.enum(["rust", "python", "cpp"]),
    },
  },
  async ({ path, language }) => textResult(invoke(["validate", path, "--language", language])),
);

server.registerTool(
  "pyla_optimize",
  {
    description: "Find deterministic optimization candidates without modifying or executing generated code.",
    inputSchema: { path: z.string() },
  },
  async ({ path }) => textResult(invoke(["optimize", path])),
);

server.registerTool(
  "pyla_compare",
  {
    description: "Run differential verification from a JSON case file; fails on any output mismatch.",
    inputSchema: { caseFile: z.string() },
  },
  async ({ caseFile }) => textResult(invoke(["compare", caseFile])),
);

server.registerTool(
  "pyla_worktree",
  {
    description: "Create, inspect, or remove an isolated Git worktree for autonomous changes.",
    inputSchema: {
      action: z.enum(["create", "status", "remove"]),
      repository: z.string(),
      path: z.string(),
      branch: z.string().optional(),
    },
  },
  async ({ action, repository, path, branch }) => {
    const args = ["worktree", action, repository, path];
    if (action === "create") {
      if (!branch) throw new Error("branch is required when creating a worktree");
      args.push(branch);
    }
    return textResult(invoke(args));
  },
);

const applySchema = {
  dryRun: z
    .boolean()
    .default(true)
    .describe("Preview the diff only (default). Set false to apply atomically."),
  validate: z
    .enum(["rust", "python", "cpp"])
    .optional()
    .describe("Toolchain that must pass before the change is kept (default: inferred)"),
  noValidate: z.boolean().optional().describe("Keep the change without running a toolchain"),
  worktree: z.string().optional().describe("Apply in a new git worktree at this path"),
  branch: z.string().optional().describe("Branch to create for worktree"),
};

function applyArgs({ dryRun, validate, noValidate, worktree, branch }) {
  const args = [];
  if (dryRun) args.push("--dry-run");
  if (validate) args.push("--validate", validate);
  if (noValidate) args.push("--no-validate");
  if (worktree || branch) {
    if (!worktree || !branch) throw new Error("worktree and branch must be given together");
    args.push("--worktree", worktree, "--branch", branch);
  }
  return args;
}

server.registerTool(
  "pyla_refactor_rename",
  {
    description:
      "Rename a function and all references across a project as one atomic change set. Skips comments/strings, refuses name collisions, rolls back if validation fails, and records an undoable history entry.",
    inputSchema: {
      from: z.string(),
      to: z.string(),
      path: z.string().default(".").describe("Project root"),
      language: z.enum(["rust", "python", "cpp"]).optional(),
      ...applySchema,
    },
  },
  async ({ from, to, path, language, ...rest }) => {
    const args = ["refactor", "rename", from, to, path];
    if (language) args.push("--language", language);
    return textResult(invoke([...args, ...applyArgs(rest)]));
  },
);

server.registerTool(
  "pyla_refactor_move",
  {
    description:
      "Move a function to another file of the same language. Does not update imports, so applying requires approve: true after reviewing the dry-run diff.",
    inputSchema: {
      name: z.string(),
      fromFile: z.string(),
      toFile: z.string(),
      path: z.string().default(".").describe("Project root"),
      approve: z.boolean().optional(),
      ...applySchema,
    },
  },
  async ({ name, fromFile, toFile, path, approve, ...rest }) => {
    const args = ["refactor", "move", name, fromFile, toFile, "--path", path];
    if (approve) args.push("--approve");
    return textResult(invoke([...args, ...applyArgs(rest)]));
  },
);

server.registerTool(
  "pyla_history",
  {
    description: "List recorded change sets (applied, rejected, undone) and per-rule statistics.",
    inputSchema: { project: z.string().default(".") },
  },
  async ({ project }) => textResult(invoke(["history", "--project", project])),
);

server.registerTool(
  "pyla_undo",
  {
    description: "Revert a recorded change set. Refuses if any of its files changed afterwards.",
    inputSchema: { id: z.string(), project: z.string().default(".") },
  },
  async ({ id, project }) => textResult(invoke(["undo", id, "--project", project])),
);

await server.connect(new StdioServerTransport());
