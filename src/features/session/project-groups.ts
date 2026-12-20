import type { Session } from "@/features/desktop/types";

export function folderKey(row: Session) {
  const id = row.codexMetadata?.projectId;
  return id ? `codex-project:${id}` : row.cwd?.trim() || "__ungrouped__";
}

interface Group {
  items: Session[];
  label: string;
  latestTs: number;
  named: boolean;
  paths: Set<string>;
}

export function projectGroupsFor(
  rows: Session[],
  timestamp: (value: string) => number,
  shortName: (cwd: string) => string,
  ungrouped: string
) {
  const groups = new Map<string, Group>();
  const labels = new Map<string, number>();
  for (const row of rows) {
    const cwd = row.cwd?.trim() ?? "";
    const key = folderKey(row);
    const ts = timestamp(row.updatedAt);
    let group = groups.get(key);
    if (!group) {
      const name = row.codexMetadata?.projectName;
      const label = name || (cwd ? shortName(cwd) : ungrouped);
      labels.set(label, (labels.get(label) ?? 0) + 1);
      group = {
        label,
        paths: new Set(),
        items: [],
        latestTs: ts,
        named: Boolean(name),
      };
      groups.set(key, group);
    }
    if (cwd) {
      group.paths.add(cwd);
    }
    group.items.push(row);
    group.latestTs = Math.max(group.latestTs, ts);
  }
  return Array.from(groups, ([key, group]) => {
    const paths = [...group.paths];
    let label = group.label;
    if ((labels.get(label) ?? 0) > 1 && paths.length) {
      label = group.named ? `${label} · ${paths[0]}` : paths[0];
    }
    return {
      key,
      label,
      fullCwd: paths.join("\n"),
      items: group.items,
      latestTs: group.latestTs,
    };
  }).sort((a, b) => {
    if (a.key === "__ungrouped__") {
      return 1;
    }
    if (b.key === "__ungrouped__") {
      return -1;
    }
    return b.latestTs - a.latestTs;
  });
}
