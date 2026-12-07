export interface RunOptions {
  cwd?: string;
  timeout?: number;
  maxBuffer?: number;
  env?: Record<string, string>;
}

export interface PylaError extends Error {
  status: number | null;
  stderr: string;
  stdout: string;
}

export interface AnalysisReport {
  files_analyzed: number;
  languages: Record<string, number>;
  diagnostics: Diagnostic[];
}

export interface Diagnostic {
  rule_id: string;
  severity: string;
  message: string;
  location: { file: string; start: number; end: number };
  suggestion: string | null;
}

export interface ValidationResult {
  language: string;
  tool: string;
  available: boolean;
  passed: boolean | null;
  detail: string;
}

export interface MigrationPlan {
  from: string;
  to: string;
  source: string;
  functions: string[];
  steps: string[];
  candidates: unknown[];
  semantic_fidelity: string;
}

export declare function analyze(path: string, options?: RunOptions): AnalysisReport;
export declare function migrate(path: string, to: string, options?: RunOptions & { output?: string; dryRun?: boolean }): MigrationPlan[] | string[] | { dry_run: true; files: string[] };

export interface ApplyOptions extends RunOptions {
  /** Preview the diff only; nothing is written. */
  dryRun?: boolean;
  /** Toolchain that must pass before the change is kept (default: inferred from changed files). */
  validate?: "rust" | "python" | "cpp";
  /** Keep the change without running a toolchain. */
  noValidate?: boolean;
  /** Apply in a new git worktree at this path (requires `branch`). */
  worktree?: string;
  branch?: string;
}

export interface ApplyReport {
  changeset_id: string;
  description: string;
  files: string[];
  validation: ValidationResult | null;
  worktree: { repository: string; path: string; branch: string } | null;
}

export interface RefactorPreview {
  changeset: unknown;
  safety: "Mechanical" | "Validated" | "RequiresApproval";
  occurrences: number;
  warnings: string[];
  diff: string;
}

export declare function refactorRename(from: string, to: string, path?: string, options?: ApplyOptions & { language?: "rust" | "python" | "cpp" }): ApplyReport | RefactorPreview;
export declare function refactorMove(name: string, fromFile: string, toFile: string, path?: string, options?: ApplyOptions & { approve?: boolean }): ApplyReport | RefactorPreview;
export declare function history(project?: string, options?: RunOptions): { entries: unknown[]; rule_stats: Record<string, { attempts: number; successes: number; failures: number }> };
export declare function undo(id: string, project?: string, options?: RunOptions): ApplyReport;
export declare function validate(path: string, language: "rust" | "python" | "cpp", options?: RunOptions): ValidationResult;
export declare function optimize(path: string, options?: RunOptions): unknown[];
export declare function compare(caseFile: string, options?: RunOptions): { passed: boolean; cases: unknown[] };
export declare function worktree(action: "create" | "status" | "remove", repository: string, path: string, branch?: string, options?: RunOptions): unknown;
export declare const PylaError: new (message: string) => PylaError;
