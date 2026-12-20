import type { MessageKey } from "@/features/desktop/i18n";
import type { DirectInput } from "./use-direct-profiles";

const userPattern = /^[a-zA-Z0-9_.][a-zA-Z0-9_.-]{0,63}$/;
const dnsLabel = /^[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?$/;
const numeric = /^[0-9.]+$/;
const ipv4Part = /^(?:0|[1-9][0-9]{0,2})$/;
const ipv6Chars = /^[a-fA-F0-9:.]+$/;
const portPattern = /^[0-9]{1,5}$/;
const unsafePath = /[\\:]/;
function validHost(host: string) {
  if (host.includes(":")) {
    if (!ipv6Chars.test(host)) {
      return false;
    }
    try {
      return new URL(`http://[${host}]/`).hostname.length > 2;
    } catch {
      return false;
    }
  }
  const labels = host.split(".");
  if (numeric.test(host)) {
    return (
      labels.length === 4 &&
      labels.every((part) => ipv4Part.test(part) && Number(part) < 256)
    );
  }
  return host.length <= 253 && labels.every((part) => dnsLabel.test(part));
}

function invalidHome(path: string) {
  const bytes = new TextEncoder();
  return (
    !path.startsWith("/") ||
    unsafePath.test(path) ||
    bytes.encode(path).length > 4087 ||
    path
      .slice(1)
      .split("/")
      .some(
        (part) =>
          !part ||
          part === "." ||
          part === ".." ||
          bytes.encode(part).length > 255
      )
  );
}

const drive = /^[a-zA-Z]:\//;
const segment = /^[\p{L}\p{N}_. -]+$/u;
const reserved = /^(?:con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³])(?: *\.|$)/i;
function invalidSegment(part: string) {
  return (
    !segment.test(part) ||
    part.trim() !== part ||
    part.endsWith(".") ||
    part.length > 255 ||
    reserved.test(part)
  );
}

// Lexical reference only. Never resolve a home, follow links or access a key.
export function keyReference(raw: string) {
  const path = raw.split("\\").join("/");
  if (path.length > 1024) {
    return;
  }
  const home = path.startsWith("~/.ssh/");
  if (!(home || drive.test(path))) {
    return;
  }
  const parts = path.slice(home ? 2 : 3).split("/");
  if (parts.some(invalidSegment) || !parts.slice(0, -1).includes(".ssh")) {
    return;
  }
  return path;
}

export function validateDirect(
  input: DirectInput,
  port: string
): MessageKey | null {
  if (!input.label || Array.from(input.label).length > 80) {
    return "ssh.invalidName";
  }
  if (!validHost(input.host)) {
    return "direct.badHost";
  }
  if (!portPattern.test(port) || input.port < 1 || input.port > 65_535) {
    return "direct.badPort";
  }
  if (!userPattern.test(input.user)) {
    return "direct.badUser";
  }
  if (
    input.identityFile &&
    (input.authentication !== "keyFile" || !keyReference(input.identityFile))
  ) {
    return "direct.keyUnsupported";
  }
  if (input.codexHome && invalidHome(input.codexHome)) {
    return "ssh.invalidHome";
  }
  return null;
}
