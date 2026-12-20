import type { MessageKey } from "@/features/desktop/i18n";
import { keyReference, validateDirect } from "./direct-validation";
import type { DirectInput } from "./use-direct-profiles";

export const maxConfigBytes = 256 * 1024;
export const sampleConfig = `Host demo-a
  HostName alpha.invalid
  User tester
  Port 2222
  IdentitiesOnly yes
  ServerAliveInterval 30
  ServerAliveCountMax 3

Host demo-b
  HostName 2001:db8::20
  User developer
  IdentityFile ~/.ssh/demo_ed25519`;

interface Block {
  alias: string;
  fields: Map<string, string>;
  line: number;
  problem?: Problem;
}
export interface Problem {
  alias?: string;
  issue: MessageKey;
  line: number;
}
type Parsed = { profiles: DirectInput[]; problems?: Problem[] } | Problem;
const aliasPattern = /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,79}$/;
const directive = /^([a-zA-Z]+)(?:[ \t]*=[ \t]*|[ \t]+)(.*)$/;
const seconds = /^(?:0|[1-9][0-9]{0,9})$/;
const integers = new Set(["serveraliveinterval", "serveralivecountmax"]);
const newline = /\r?\n/;
const controls = /[\p{Cc}\p{Cf}]/u;
const tabs = /\t/g;
const unsupportedSpace = /[^\S ]/u;
function invalidLine(source: string) {
  const value = source.replace(tabs, " ");
  return (
    source.length > 4096 || controls.test(value) || unsupportedSpace.test(value)
  );
}
const words = /[ \t]/;
const allowed = new Set([
  "hostname",
  "user",
  "port",
  "identityfile",
  "identitiesonly",
  ...integers,
]);
const scopeDirectives = new Set(["include", "match"]);
const dynamic = new Set(["localcommand", "remotecommand", "knownhostscommand"]);

function candidate(block: Block): DirectInput | Problem {
  const { alias, fields, line } = block;
  const port = fields.get("port") ?? "22";
  const input: DirectInput = {
    label: alias,
    importedFrom: alias,
    host: (fields.get("hostname") ?? "").toLowerCase(),
    user: fields.get("user") ?? "",
    port: Number(port),
    codexHome: null,
    authentication: fields.has("identityfile") ? "keyFile" : "agent",
    cache: "strict",
  };
  if (!(input.host && input.user)) {
    return { line, issue: "direct.missing" };
  }
  if (fields.has("identityfile")) {
    input.identityFile = fields.get("identityfile");
  }
  if (fields.has("identitiesonly")) {
    input.identitiesOnly = fields.get("identitiesonly") === "yes";
  }
  if (fields.has("serveraliveinterval")) {
    input.serverAliveInterval = Number(fields.get("serveraliveinterval"));
  }
  if (fields.has("serveralivecountmax")) {
    input.serverAliveCountMax = Number(fields.get("serveralivecountmax"));
  }
  const issue = validateDirect(input, port);
  return issue ? { line, issue } : input;
}

function setReference(block: Block, value: string): MessageKey | null {
  const quoted = value.startsWith('"') && value.endsWith('"');
  const reference = keyReference(quoted ? value.slice(1, -1) : value);
  if (!reference || (!quoted && words.test(value))) {
    return "direct.keyUnsupported";
  }
  block.fields.set("identityfile", reference);
  return null;
}

function setField(
  block: Block,
  name: string,
  value: string
): MessageKey | null {
  if (name === "proxyjump" || name === "proxycommand") {
    return "direct.proxy";
  }
  if (dynamic.has(name)) {
    return "direct.dynamic";
  }
  if (!allowed.has(name)) {
    return "direct.unsupported";
  }
  if (block.fields.has(name)) {
    return "direct.repeated";
  }
  if (name === "identityfile") {
    return setReference(block, value);
  }
  if (name === "identitiesonly") {
    const flag = value.toLowerCase();
    if (flag !== "yes" && flag !== "no") {
      return "direct.badIdentities";
    }
    block.fields.set(name, flag);
    return null;
  }
  if (
    integers.has(name) &&
    (!seconds.test(value) || Number(value) > 2_147_483_647)
  ) {
    return "direct.badKeepalive";
  }
  if (!value || words.test(value)) {
    return "direct.syntax";
  }
  block.fields.set(name, value);
  return null;
}

// Scope changes are file-wide errors. A literal Host may fail independently.
export function parseStaticConfig(raw: string): Parsed {
  if (new TextEncoder().encode(raw).length > maxConfigBytes) {
    return { line: 0, issue: "direct.tooLarge" };
  }
  const blocks: Block[] = [];
  const aliases = new Set<string>();
  const lines = raw.split(newline);
  let current: Block | undefined;
  for (const [index, source] of lines.entries()) {
    const line = index + 1;
    if (invalidLine(source)) {
      return { line, issue: "direct.syntax" };
    }
    const text = source.trim();
    if (!text || text.startsWith("#")) {
      continue;
    }
    const match = directive.exec(text);
    if (!match) {
      return { line, issue: "direct.syntax" };
    }
    const name = match[1].toLowerCase();
    const value = match[2];
    if (name === "host") {
      current = { line, alias: value, fields: new Map() };
      const problem = addBlock(blocks, aliases, current);
      if (problem) {
        return { line, issue: problem };
      }
      continue;
    }
    if (scopeDirectives.has(name)) {
      return { line, issue: "direct.dynamic" };
    }
    if (!current) {
      return { line, issue: "direct.unsupported" };
    }
    const issue = setField(current, name, value);
    if (issue) {
      current.problem ??= { line, issue };
    }
  }
  return collect(blocks);
}

function addBlock(
  blocks: Block[],
  aliases: Set<string>,
  block: Block
): MessageKey | null {
  const value = block.alias;
  if (!aliasPattern.test(value)) {
    return "direct.aliasInvalid";
  }
  if (aliases.has(value.toLowerCase())) {
    return "direct.repeated";
  }
  if (blocks.length >= 128) {
    return "direct.tooMany";
  }
  aliases.add(value.toLowerCase());
  blocks.push(block);
  return null;
}

function collect(blocks: Block[]): Parsed {
  if (!blocks.length) {
    return { line: 0, issue: "direct.missing" };
  }
  const profiles: DirectInput[] = [];
  const problems: Problem[] = [];
  for (const block of blocks) {
    const result = block.problem ?? candidate(block);
    if ("issue" in result) {
      problems.push({ ...result, alias: block.alias });
      continue;
    }
    profiles.push(result);
  }
  if (!profiles.length && problems.length === 1) {
    return problems[0];
  }
  return problems.length ? { profiles, problems } : { profiles };
}
