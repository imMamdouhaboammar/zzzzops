import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";

const MAX_INSTRUCTION_CHARS = 10_000;
const MAX_SINGLE_FILE_CHARS = 4_000;

const ROOT_INSTRUCTION_FILES = [
  "AGENTS.md",
  "CLAUDE.md",
  ".github/copilot-instructions.md",
  ".cursorrules",
];

const SKILL_ROOTS = [".agents/skills", "skills"];

export interface DiscoveredSkill {
  name: string;
  description: string;
  path: string;
}

function parseFrontmatter(content: string): { name?: string; description?: string } {
  const match = content.match(/^---\r?\n([\s\S]*?)\r?\n---/);
  if (!match) return {};
  const result: { name?: string; description?: string } = {};
  for (const line of match[1].split(/\r?\n/)) {
    const m = line.match(/^(name|description)\s*:\s*(.+)$/);
    if (!m) continue;
    const key = m[1] as "name" | "description";
    const val = m[2].trim().replace(/^['"]|['"]$/g, "");
    if (val) result[key] = val;
  }
  return result;
}

export function discoverRepoSkills(worktree: string): DiscoveredSkill[] {
  const skills: DiscoveredSkill[] = [];
  const seen = new Set<string>();

  for (const relRoot of SKILL_ROOTS) {
    const absRoot = join(worktree, relRoot);
    if (!existsSync(absRoot)) continue;
    let entries;
    try {
      entries = readdirSync(absRoot, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const entry of entries) {
      if (!entry.isDirectory()) continue;
      const skillFile = join(absRoot, entry.name, "SKILL.md");
      if (!existsSync(skillFile)) continue;
      const relPath = relative(worktree, skillFile).replace(/\\/g, "/");
      if (seen.has(relPath)) continue;
      seen.add(relPath);
      try {
        const raw = readFileSync(skillFile, "utf8").slice(0, 2048);
        const fm = parseFrontmatter(raw);
        skills.push({
          name: fm.name || entry.name,
          description: fm.description || "",
          path: relPath,
        });
      } catch {
        // Ignore unreadable skill files.
      }
    }
  }
  return skills.sort((a, b) => a.name.localeCompare(b.name));
}

function collectInstructionFiles(worktree: string): Array<{ path: string; content: string }> {
  const found: Array<{ path: string; content: string }> = [];
  let remaining = MAX_INSTRUCTION_CHARS;

  const tryAdd = (relPath: string) => {
    if (remaining <= 0) return;
    const abs = join(worktree, relPath);
    if (!existsSync(abs)) return;
    try {
      if (!statSync(abs).isFile()) return;
      const raw = readFileSync(abs, "utf8").trim();
      if (!raw) return;
      const limit = Math.min(MAX_SINGLE_FILE_CHARS, remaining);
      const clipped =
        raw.length > limit ? `${raw.slice(0, limit)}\n...[truncated]` : raw;
      found.push({ path: relPath, content: clipped });
      remaining -= clipped.length;
    } catch {
      // Ignore unreadable instruction files.
    }
  };

  for (const rel of ROOT_INSTRUCTION_FILES) {
    tryAdd(rel);
  }

  const cursorRulesDir = join(worktree, ".cursor", "rules");
  if (existsSync(cursorRulesDir)) {
    try {
      const files = readdirSync(cursorRulesDir, { withFileTypes: true })
        .filter((e) => e.isFile() && /\.(md|mdc)$/i.test(e.name))
        .map((e) => e.name)
        .sort();
      for (const name of files) {
        tryAdd(`.cursor/rules/${name}`);
      }
    } catch {
      // Ignore unreadable rules directory.
    }
  }

  return found;
}

function summarizeManifests(worktree: string): string[] {
  const notes: string[] = [];
  const pkgPath = join(worktree, "package.json");
  if (existsSync(pkgPath)) {
    try {
      const pkg = JSON.parse(readFileSync(pkgPath, "utf8")) as Record<string, unknown>;
      const scripts =
        pkg.scripts && typeof pkg.scripts === "object"
          ? Object.entries(pkg.scripts as Record<string, unknown>)
              .slice(0, 12)
              .map(([k, v]) => `${k}: ${String(v)}`)
              .join("; ")
          : "";
      const lockfile = existsSync(join(worktree, "bun.lock")) || existsSync(join(worktree, "bun.lockb"))
        ? "bun"
        : existsSync(join(worktree, "pnpm-lock.yaml"))
          ? "pnpm"
          : existsSync(join(worktree, "package-lock.json"))
            ? "npm"
            : "node/bun";
      notes.push(`package.json (pm=${lockfile}${scripts ? `, scripts: ${scripts}` : ""})`);
    } catch {
      notes.push("package.json");
    }
  }
  for (const manifest of ["Cargo.toml", "pyproject.toml", "go.mod", "Makefile"]) {
    if (existsSync(join(worktree, manifest))) {
      notes.push(manifest);
    }
  }
  return notes;
}

// Discovers repository instructions (AGENTS.md, CLAUDE.md, .cursor/rules),
// repo skills (.agents/skills/<name>/SKILL.md, skills/<name>/SKILL.md), and
// project manifests so the autonomous agent follows project conventions automatically.
export function discoverRepoContext(worktree: string): string {
  const sections: string[] = [];

  const manifests = summarizeManifests(worktree);
  if (manifests.length > 0) {
    sections.push(`## Repository Tooling & Manifests\n${manifests.map((m) => `- ${m}`).join("\n")}`);
  }

  const instructions = collectInstructionFiles(worktree);
  if (instructions.length > 0) {
    const blocks = instructions.map(
      (f) => `### ${f.path}\n${f.content}`,
    );
    sections.push(`## Repository Rules & Instructions\n${blocks.join("\n\n")}`);
  }

  const skills = discoverRepoSkills(worktree);
  if (skills.length > 0) {
    const lines = skills.slice(0, 50).map((s) =>
      s.description
        ? `- **${s.name}** (\`${s.path}\`): ${s.description}`
        : `- **${s.name}** (\`${s.path}\`)`,
    );
    sections.push(
      `## Repository Skills\nRead any relevant skill file with \`read_file\` before implementing changes:\n${lines.join("\n")}`,
    );
  }

  return sections.join("\n\n");
}
