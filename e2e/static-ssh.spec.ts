import { expect, test } from "@playwright/test";
import {
  maxConfigBytes,
  parseStaticConfig,
} from "../src/features/sources/static-ssh";

const valid = "Host garden\nHostName DEMO.invalid\nUser tester\n";
test("static subset supports explicit aliases, CRLF, defaults and normalized key references", () => {
  const result = parseStaticConfig(
    [
      "# 合成样例",
      "hOsT = garden",
      " HostName=DEMO.invalid",
      " USER tester",
      "Host v6",
      "HostName 2001:db8::1",
      "User runner",
      "Port 65535",
      "IdentityFile C:/Lab/.ssh/test_key",
    ].join("\r\n")
  );
  expect(result).toEqual({
    profiles: [
      {
        label: "garden",
        importedFrom: "garden",
        host: "demo.invalid",
        user: "tester",
        port: 22,
        authentication: "agent",
        cache: "strict",
        codexHome: null,
      },
      {
        label: "v6",
        identityFile: "C:/Lab/.ssh/test_key",
        importedFrom: "v6",
        host: "2001:db8::1",
        user: "runner",
        port: 65_535,
        authentication: "keyFile",
        cache: "strict",
        codexHome: null,
      },
    ],
  });
});
test("unsupported routing, trust and dynamic directives reject even earlier aliases", () => {
  for (const field of [
    "ProxyJump",
    "ProxyCommand",
    "Match exec",
    "Include",
    "LocalCommand",
    "RemoteCommand",
    "KnownHostsCommand",
    "StrictHostKeyChecking",
    "UserKnownHostsFile",
    "IdentityAgent",
    "ForwardAgent",
    "CanonicalizeHostname",
    "BatchMode",
  ]) {
    const result = parseStaticConfig(`${valid}${field} hidden`);
    expect(result).toMatchObject({ line: 4, issue: expect.any(String) });
    expect(JSON.stringify(result)).not.toContain("hidden");
  }
});
test("ambiguous scopes and invalid single hosts never yield candidates", () => {
  for (const value of [
    "Host *",
    "Host !demo",
    "Host a b",
    "Host GARDEN",
    "User duplicate",
    "Port 0",
    "Port -22",
    "Port 65536",
    "Port 22x",
    "Port 22 23",
    "IdentityFile ~/.ssh/%h",
    "IdentityFile ~/.ssh/../k",
    "IdentityFile C:/../.ssh/foo",
    "IdentityFile ~/.ssh/key\nIdentityFile ~/.ssh/key2",
    "Unknown field",
    "HostName another",
    "User bad\u0000",
  ]) {
    expect(parseStaticConfig(valid.concat(value))).toHaveProperty("issue");
  }
  for (const value of [
    "",
    "Host foo\nUser me",
    "User me\nHost foo",
    "Host foo\nHostName %h\nUser a",
    "Host a\nHostName 999.2.3.4\nUser me",
    "Host a\nHostName example.invalid\nUser -F",
  ]) {
    expect(parseStaticConfig(value)).toHaveProperty("issue");
  }
});
test("bounds apply before offering profiles", () => {
  expect(parseStaticConfig("x".repeat(maxConfigBytes + 1))).toEqual({
    line: 0,
    issue: "direct.tooLarge",
  });
  expect(parseStaticConfig("x".repeat(4097))).toEqual({
    line: 1,
    issue: "direct.syntax",
  });
  const entries = Array.from({ length: 129 }, (_, i) =>
    valid.replace("garden", String(i))
  );
  expect(parseStaticConfig(entries.join(""))).toMatchObject({
    issue: "direct.tooMany",
  });
});

test("literal hosts isolate unsupported routes, bad options and incomplete entries", () => {
  const result = parseStaticConfig(
    [
      "Host bad",
      "ProxyCommand PRIVATE_SCRIPT",
      "Host ok",
      "HostName demo.invalid",
      "User dev",
      "IdentityFile ~/.ssh/sample",
      "IdentitiesOnly YES",
      "ServerAliveInterval 30",
      "ServerAliveCountMax=0",
      "Host invalid",
      "IdentitiesOnly maybe",
      "Host missing",
      "HostName demo2.invalid",
    ].join("\n")
  );
  expect(result).toMatchObject({
    profiles: [
      {
        label: "ok",
        identityFile: "~/.ssh/sample",
        identitiesOnly: true,
        serverAliveInterval: 30,
        serverAliveCountMax: 0,
      },
    ],
    problems: [
      { alias: "bad", line: 2, issue: "direct.proxy" },
      { alias: "invalid", line: 11, issue: "direct.badIdentities" },
      { alias: "missing", line: 12, issue: "direct.missing" },
    ],
  });
  expect(JSON.stringify(result)).not.toContain("PRIVATE_SCRIPT");
});
test("auth flags, Windows references and keepalive limits stay literal", () => {
  for (const path of [
    "~/.ssh/test_key",
    "C:/Users/demo/.ssh/test_key",
    String.raw`C:\Users\demo\.ssh\test_key`,
    '"D:/Test User/.ssh/密钥"',
  ]) {
    const parsed = parseStaticConfig(
      [
        valid.trimEnd(),
        "IdentitiesOnly no",
        "ServerAliveInterval=0",
        "ServerAliveCountMax 2147483647",
        "IdentityFile ".concat(path),
      ].join("\n")
    );
    expect(parsed).toMatchObject({
      profiles: [
        {
          identitiesOnly: false,
          serverAliveInterval: 0,
          serverAliveCountMax: 2_147_483_647,
          identityFile: path.split('"').join("").split("\\").join("/"),
        },
      ],
    });
  }
  for (const line of [
    "IdentitiesOnly 1",
    "ServerAliveCountMax 2147483648",
    "ServerAliveInterval -1",
    "ServerAliveInterval 1m",
    "ServerAliveCountMax 1.5",
    "IdentitiesOnly yes\nIdentitiesOnly no",
    "IdentityFile ~/.ssh/CON.txt",
    "IdentityFile ~/.ssh/a:b",
    "IdentityFile C:\\tmp\\key",
    "IdentityFile ~/.ssh/test/../key",
    "IdentityFile \\\\server\\.ssh\\name",
    "IdentityFile ~/.ssh/COM1",
    "IdentityFile ~/.ssh/a%h",
  ]) {
    expect(parseStaticConfig(valid.concat(line))).toHaveProperty("issue");
  }
});
test("a later scope change blocks all previously valid aliases", () => {
  for (const line of [
    "Match exec hidden",
    "Include other",
    "Host *",
    "Host one two",
    "Host !other",
    "Host GARDEN",
  ]) {
    const result = parseStaticConfig(
      valid.concat("Host other\nProxyJump hidden\n", line)
    );
    expect(result).toHaveProperty("issue");
    expect(result).not.toHaveProperty("profiles");
  }
});
