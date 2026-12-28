import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { execFileSync } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { StandInPort } from "./stand-in-port";
import { AGENT_COMMAND, ensureAgentBuilt, StandInHub, startAgentProcess, UnservedHub, until, type AgentProcess, type HubConnection, type WireFrame } from "./agent-process";

const SECRET = "contract-secret";
const CHUNK = 256 * 1024;

const scratch: string[] = [];
function tempDir(): string {
  const dir = mkdtempSync(join(tmpdir(), "jake-agent-"));
  scratch.push(dir);
  return dir;
}

const hubs: Array<StandInHub | UnservedHub> = [];
const agents: AgentProcess[] = [];
const standInPorts: StandInPort[] = [];

// A build after a change takes far longer than one case may, so the agent is built before any.
beforeAll(ensureAgentBuilt, 600_000);

afterAll(async () => {
  await Promise.all(agents.map((agent) => agent.stop()));
  for (const hub of hubs) hub.stop();
  for (const port of standInPorts) port.stop();
  for (const dir of scratch) rmSync(dir, { recursive: true, force: true });
});

function unservedHub(): UnservedHub {
  const hub = new UnservedHub();
  hubs.push(hub);
  return hub;
}

function standInHub(): StandInHub {
  const hub = new StandInHub(SECRET);
  hubs.push(hub);
  return hub;
}

function agent(hubUrl: string, env: Record<string, string> = {}, home = tempDir(), secret = SECRET): AgentProcess {
  const started = startAgentProcess({ hubUrl, secret, name: "box", home, env: { JAKE_REDIAL_BASE_MS: "20", ...env } });
  agents.push(started);
  return started;
}

function sha256(data: Uint8Array | string): string {
  return createHash("sha256").update(data).digest("hex");
}

function bytesOf(frame: WireFrame): Buffer {
  return Buffer.from((frame.chunk as { base64: string }).base64, "base64");
}

function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

/** A run's frames gathered until it ends: its output by stream, and the exit or error that ended it. */
interface Run {
  stdout: string;
  stderr: string;
  end: WireFrame;
  output: WireFrame[];
}

let nextId = 0;

async function run(connection: HubConnection, command: string, extra: Record<string, unknown> = {}, timeoutMs = 5_000): Promise<Run> {
  const id = `r${nextId++}`;
  connection.send({ type: "exec", id, shell: "linux", command, cwd: null, env: {}, distro: null, ...extra });
  const end = await connection.next((f) => f.id === id && (f.type === "exit" || f.type === "error"), `the end of ${id}`, timeoutMs);
  const output = connection.all((f) => f.id === id && (f.type === "stdout" || f.type === "stderr"));
  const text = (kind: string) =>
    Buffer.concat(output.filter((f) => f.type === kind).map(bytesOf)).toString("utf8");
  return { stdout: text("stdout"), stderr: text("stderr"), end, output };
}

describe("the handshake and the connection", () => {
  let hub: StandInHub;
  let process_: AgentProcess;
  let first: HubConnection;

  beforeAll(async () => {
    hub = standInHub();
    process_ = agent(hub.url, { JAKE_HEARTBEAT_MS: "100" });
    first = await hub.welcomed(0);
  });

  test("dials with the shared secret and says hello with its name, version and this host's shells", () => {
    const hello = first.frames[0] as WireFrame;
    expect(hello).toMatchObject({ type: "hello", v: 1, agent: "box", capabilities: ["exec:linux", "transfer", "stream:22"] });
    expect(typeof hello.agentVersion).toBe("string");
    expect(hello.agentVersion).not.toBe("");
  });

  test("records the welcome in its local log, where the installer looks for it", async () => {
    await until("the welcomed event", () => process_.log().some((line) => line.event === "welcomed"));
  });

  test("answers a ping with a pong echoing the clock, and pings on its own interval", async () => {
    first.send({ type: "ping", ts: 4242 });
    await first.next((f) => f.type === "pong" && f.ts === 4242, "the pong");
    await first.next((f) => f.type === "ping" && typeof f.ts === "number", "the agent's own ping");
  });

  test("ignores a frame it cannot read and keeps the connection", async () => {
    first.sendRaw("not json");
    first.send({ type: "call", id: "x" });
    first.send({ type: "ping", ts: 7 });
    await first.next((f) => f.type === "pong" && f.ts === 7, "the pong after the noise");
    expect(first.closed).toBe(false);
  });

  test("drops a hub that falls silent past the liveness window and dials again", async () => {
    // From here the hub answers nothing, so only the agent's own pings cross.
    await until("the silent socket to close", () => first.closed, 3_000);
    const second = await hub.connection(1);
    expect(second.frames[0]).toMatchObject({ type: "hello", agent: "box" });
  });

  test("a reject ends the connection, is logged as rejected, and the agent dials again", async () => {
    const second = hub.connections[1] as HubConnection;
    second.send({ type: "reject", reason: "name taken" });
    await until("the rejected socket to close", () => second.closed);
    await hub.connection(2);
    expect(process_.log().some((line) => line.event === "rejected" && line.reason === "name taken")).toBe(true);
  });

  test("a socket the hub closes is dialed again", async () => {
    const third = await hub.welcomed(2);
    third.close();
    await hub.connection(3);
  });
});

/** A private root and a certificate for 127.0.0.1 signed by it, as PEM files under `dir`. */
function privateRoot(dir: string): { root: string; cert: string; key: string } {
  const openssl = (...args: string[]) => {
    const result = Bun.spawnSync(["openssl", ...args], { cwd: dir, stdin: "ignore", stdout: "ignore", stderr: "pipe" });
    if (result.exitCode !== 0) throw new Error(`openssl ${args[0]}: ${result.stderr.toString()}`);
  };
  const ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"];
  openssl("req", "-x509", ...ec, "-keyout", "root.key", "-out", "root.pem", "-subj", "/CN=test root", "-days", "1");
  openssl("req", ...ec, "-keyout", "hub.key", "-out", "hub.csr", "-subj", "/CN=127.0.0.1");
  writeFileSync(join(dir, "hub.ext"), "subjectAltName=IP:127.0.0.1\nbasicConstraints=CA:FALSE\n");
  openssl("x509", "-req", "-in", "hub.csr", "-CA", "root.pem", "-CAkey", "root.key", "-CAcreateserial", "-out", "hub.pem", "-days", "1", "-extfile", "hub.ext");
  return { root: join(dir, "root.pem"), cert: readFileSync(join(dir, "hub.pem"), "utf8"), key: readFileSync(join(dir, "hub.key"), "utf8") };
}

describe("a hub over TLS", () => {
  test("is trusted through the machine's own trust store, where a network that inspects TLS puts its root", async () => {
    const pki = privateRoot(tempDir());
    const hub = new StandInHub(SECRET, { cert: pki.cert, key: pki.key });
    hubs.push(hub);
    agent(hub.url, { SSL_CERT_FILE: pki.root });
    expect((await hub.connection(0)).frames[0]).toMatchObject({ type: "hello", agent: "box" });
  });
});

describe("a dial that does not open", () => {
  test("a refused secret is logged as rejected, and a hub that does not serve it as dial-failed", async () => {
    const hub = standInHub();
    const refused = agent(hub.url, {}, tempDir(), "wrong-secret");
    await until("the rejected event", () => refused.log().some((line) => line.event === "rejected" && line.status === 401));

    const nowhere = agent(unservedHub().url);
    await until("the dial-failed event", () => nowhere.log().some((line) => line.event === "dial-failed"));
    expect(nowhere.log().some((line) => line.event === "rejected")).toBe(false);
  });

  test("a missing required key stops the agent and names the key", async () => {
    const home = tempDir();
    ensureAgentBuilt();
    const child = Bun.spawn([...AGENT_COMMAND], {
      cwd: home,
      env: { PATH: process.env.PATH ?? "", HOME: home, JAKE_HUB_URL: "ws://127.0.0.1:9", JAKE_AGENT_NAME: "box" },
      stdin: "ignore",
      stdout: "ignore",
      stderr: "pipe",
    });
    expect(await child.exited).not.toBe(0);
    expect(await new Response(child.stderr).text()).toContain("JAKE_SECRET");
  });
});

describe("running commands", () => {
  let connection: HubConnection;
  let work: string;

  beforeAll(async () => {
    const hub = standInHub();
    agent(hub.url);
    connection = await hub.welcomed(0);
    work = tempDir();
  });

  test("streams output as it is produced, before the command ends", async () => {
    const go = join(work, "go");
    const id = "streaming";
    connection.send({
      type: "exec",
      id,
      shell: "linux",
      command: `printf first; while [ ! -e '${go}' ]; do sleep 0.01; done; printf second`,
      cwd: null,
      env: {},
      distro: null,
    });
    const first = await connection.next((f) => f.id === id && f.type === "stdout", "the first chunk");
    expect(bytesOf(first).toString()).toBe("first");
    expect(connection.all((f) => f.id === id && f.type === "exit")).toEqual([]);
    writeFileSync(go, "");
    const exit = await connection.next((f) => f.id === id && f.type === "exit", "the exit");
    expect(exit).toMatchObject({ code: 0, signal: null, canceled: false });
    const chunks = connection.all((f) => f.id === id && f.type === "stdout");
    expect(Buffer.concat(chunks.map(bytesOf)).toString()).toBe("firstsecond");
    expect(chunks.map((f) => f.seq)).toEqual(chunks.map((_, index) => index));
  });

  test("keeps stdout and stderr apart in one sequence and reports a non-zero exit", async () => {
    const result = await run(connection, "echo out; echo err >&2; exit 3");
    expect(result.stdout).toBe("out\n");
    expect(result.stderr).toBe("err\n");
    expect(result.end).toMatchObject({ type: "exit", code: 3, canceled: false });
    expect(result.output.map((f) => f.seq).sort()).toEqual(result.output.map((_, index) => index));
  });

  test("runs in the requested directory with the environment overlay over the agent's own", async () => {
    const result = await run(connection, 'printf "%s|%s|%s" "$GREETING" "$PWD" "${PATH:+kept}"', { cwd: work, env: { GREETING: "안녕" } });
    expect(result.stdout).toBe(`안녕|${work}|kept`);
  });

  test("a command naming a shell this host has none of runs in the host's own shell", async () => {
    // The console sends PowerShell when its caller names no shell, whatever the machine is.
    const result = await run(connection, "echo $0 here", { shell: "powershell" });
    expect(result.stdout).toBe("bash here\n");
    expect(result.end).toMatchObject({ type: "exit", code: 0 });
  });

  test("an empty working directory names none", async () => {
    const result = await run(connection, "true", { cwd: "" });
    expect(result.end).toMatchObject({ type: "exit", code: 0 });
  });

  test("a command that cannot start is reported as an error, not an exit", async () => {
    const result = await run(connection, "true", { cwd: join(work, "no-such-dir") });
    expect(result.end).toMatchObject({ type: "error", code: "spawn-failed" });
  });

  test("a cancel ends the command's whole process tree and is reported as a cancel", async () => {
    const id = "canceled";
    connection.send({ type: "exec", id, shell: "linux", command: "sleep 300 & echo $!; wait", cwd: null, env: {}, distro: null });
    const pid = Number.parseInt(bytesOf(await connection.next((f) => f.id === id && f.type === "stdout", "the child pid")).toString(), 10);
    expect(alive(pid)).toBe(true);
    connection.send({ type: "cancel", id });
    const exit = await connection.next((f) => f.id === id && f.type === "exit", "the canceled exit");
    expect(exit.canceled).toBe(true);
    await until("the grandchild to be gone", () => !alive(pid));
  });

  test("a cancel for a command that already ended changes nothing", async () => {
    const result = await run(connection, "true");
    connection.send({ type: "cancel", id: (result.end as WireFrame).id });
    const after = await run(connection, "echo still");
    expect(after.stdout).toBe("still\n");
  });
});

// A stand-in for the Windows PowerShell a WSL host reaches through interop: it records the arguments it was
// started with, one to a line, and answers with a marker of its own, so a test holds what the agent routed
// without starting anything Windows.
function standInPowerShell(dir: string): { file: string; argv: string } {
  const file = join(dir, "powershell.exe");
  const argv = join(dir, "powershell.argv");
  writeFileSync(file, `#!/bin/sh\nprintf '%s\\n' "$@" > '${argv}'\nprintf 'windows here\\n'\n`, { mode: 0o755 });
  return { file, argv };
}

/** The script a stand-in PowerShell was handed: the payload after `-EncodedCommand`, read back as UTF-16LE. */
function encodedScript(argv: string): string {
  const args = readFileSync(argv, "utf8").split("\n");
  const at = args.indexOf("-EncodedCommand");
  expect(at).toBeGreaterThan(0);
  return Buffer.from(args[at + 1] ?? "", "base64").toString("utf16le");
}

/**
 * An agent told its host is Linux under WSL reaching Windows as `powershell`, so the host's own Windows is
 * never started (docs/architecture.md, 「Running commands」). Its machine fingerprint stands kept, for the
 * same reason (docs/architecture.md, 「The machine's fingerprint」).
 */
function wslAgent(hubUrl: string, powershell: string, env: Record<string, string> = {}, home = tempDir()): AgentProcess {
  const data = join(home, ".local", "share", "jake");
  mkdirSync(data, { recursive: true });
  writeFileSync(join(data, "machine-fingerprint"), "f".repeat(32));
  return agent(hubUrl, { JAKE_WSL: "1", JAKE_WINDOWS_POWERSHELL: powershell, ...env }, home);
}

/**
 * A stand-in for WSL's `wslpath` in a folder of its own, to stand first on the agent's PATH: `-u` maps a path on
 * drive C to the same path under `<root>/c`, as WSL's mount would, and refuses every other drive as WSL refuses one
 * it has no mount for.
 */
function standInWslpath(dir: string, root: string): string {
  writeFileSync(
    join(dir, "wslpath"),
    `#!/bin/sh\ncase "$2" in\n  C:*) printf '%s\\n' "$2" | sed -e 's|^C:|${root}/c|' -e 's|\\\\|/|g' ;;\n  *) echo "wslpath: $2: no mount for that drive" >&2; exit 1 ;;\nesac\n`,
    { mode: 0o755 },
  );
  return dir;
}

describe("a Linux host under WSL that reaches its Windows", () => {
  let connection: HubConnection;
  let argv: string;

  beforeAll(async () => {
    const standIn = standInPowerShell(tempDir());
    argv = standIn.argv;
    const hub = standInHub();
    wslAgent(hub.url, standIn.file);
    connection = await hub.welcomed(0);
  });

  test("advertises Windows PowerShell beside its own shell", () => {
    expect((connection.frames[0] as WireFrame).capabilities).toEqual(["exec:linux", "exec:powershell", "transfer", "stream:22", "stream:7575"]);
  });

  test("runs a command naming PowerShell through the Windows beside it, the command intact in its script", async () => {
    const command = 'Write-Output "it\'s"';
    const result = await run(connection, command, { shell: "powershell" });
    expect(result.stdout).toBe("windows here\n");
    expect(result.end).toMatchObject({ type: "exit", code: 0 });
    expect(encodedScript(argv)).toEndWith(`\n${command}`);
  });

  test("enters a Windows working directory in the script, since the Linux side cannot start in one", async () => {
    const result = await run(connection, "Get-Location", { shell: "powershell", cwd: "C:\\work" });
    expect(result.stdout).toBe("windows here\n");
    expect(encodedScript(argv)).toEndWith("\nSet-Location -LiteralPath 'C:\\work'\nGet-Location");
  });

  test("keeps its own Linux shell for a command naming it", async () => {
    const result = await run(connection, "echo bash here");
    expect(result.stdout).toBe("bash here\n");
  });
});

describe("a file sent to a Windows path on a Linux host under WSL that reaches its Windows", () => {
  let connection: HubConnection;
  let home: string;
  let windows: string;

  beforeAll(async () => {
    const standIn = standInPowerShell(tempDir());
    windows = tempDir();
    home = tempDir();
    const tools = standInWslpath(tempDir(), windows);
    const hub = standInHub();
    wslAgent(hub.url, standIn.file, { PATH: `${tools}:${process.env.PATH ?? ""}` }, home);
    connection = await hub.welcomed(0);
  });

  function sent(id: string, path: string, content: Buffer): void {
    connection.send({ type: "transfer-begin", id, direction: "upload", path, total: content.length, checksum: sha256(content) });
    connection.send({ type: "transfer-chunk", id, seq: 0, chunk: { bytes: content.length, base64: content.toString("base64") } });
    connection.send({ type: "transfer-end", id, total: content.length, checksum: sha256(content) });
  }

  test("lands where Windows reads that path, as wslpath maps it, and nowhere under the agent's own folder", async () => {
    mkdirSync(join(windows, "c", "Users", "tester", "spool"), { recursive: true });
    const content = Buffer.from("{\"script\":\"Write-Output 1\"}");
    sent("w1", "C:\\Users\\tester\\spool\\run-1.json", content);
    const end = await connection.next((f) => f.id === "w1", "the upload's answer");
    expect(end).toMatchObject({ type: "transfer-end", total: content.length });
    expect(readFileSync(join(windows, "c", "Users", "tester", "spool", "run-1.json"), "utf8")).toBe(content.toString());
    expect(readdirSync(home).filter((name) => name.startsWith("C:"))).toEqual([]);
  });

  test("a Windows path wslpath cannot map fails, naming the path and wslpath's own reason", async () => {
    const content = Buffer.from("x");
    sent("w2", "D:\\nowhere\\run-2.json", content);
    const answer = await connection.next((f) => f.id === "w2", "the mapping's error");
    expect(answer).toMatchObject({ type: "error", code: "fs-error" });
    expect(String(answer.message)).toContain("D:\\nowhere\\run-2.json is a Windows path this WSL host could not map");
    expect(String(answer.message)).toContain("no mount for that drive");
    expect(readdirSync(home).filter((name) => name.startsWith("D:") || name.endsWith(".part"))).toEqual([]);
  });

  test("a path of its own Linux stands as given", async () => {
    const content = Buffer.from("linux");
    const path = join(tempDir(), "own.bin");
    sent("w3", path, content);
    await connection.next((f) => f.id === "w3", "the upload's answer");
    expect(readFileSync(path, "utf8")).toBe("linux");
  });
});

describe("a Linux host under WSL that reaches no Windows", () => {
  let connection: HubConnection;

  beforeAll(async () => {
    const hub = standInHub();
    wslAgent(hub.url, "none");
    connection = await hub.welcomed(0);
  });

  test("advertises its own shell alone", () => {
    expect((connection.frames[0] as WireFrame).capabilities).toEqual(["exec:linux", "transfer", "stream:22"]);
  });

  test("runs a command naming PowerShell in its own shell", async () => {
    const result = await run(connection, "echo bash here", { shell: "powershell" });
    expect(result.stdout).toBe("bash here\n");
  });
});

describe("the caps on a command", () => {
  let connection: HubConnection;

  beforeAll(async () => {
    const hub = standInHub();
    agent(hub.url, { JAKE_EXEC_MAX_OUTPUT_BYTES: "1000", JAKE_EXEC_TIMEOUT_MS: "300" });
    connection = await hub.welcomed(0);
  });

  test("output past the cap stops the command and says so as its last line", async () => {
    const result = await run(connection, "yes");
    expect(result.stdout.length).toBeLessThanOrEqual(1000);
    expect(result.stderr).toContain("[jake] output cap of 1000 bytes reached; command terminated");
    expect(result.end).toMatchObject({ type: "exit", canceled: false });
  });

  test("a command past the time limit is stopped and says so as its last line", async () => {
    const result = await run(connection, "sleep 300");
    expect(result.stderr).toContain("[jake] time limit of 300 ms reached; command terminated");
    expect(result.end).toMatchObject({ type: "exit", canceled: false });
  });
});

describe("a dropped socket", () => {
  test("ends every command that was running over it", async () => {
    const hub = standInHub();
    agent(hub.url);
    const connection = await hub.welcomed(0);
    const id = "orphan";
    connection.send({ type: "exec", id, shell: "linux", command: "sleep 300 & echo $!; wait", cwd: null, env: {}, distro: null });
    const pid = Number.parseInt(bytesOf(await connection.next((f) => f.id === id && f.type === "stdout", "the child pid")).toString(), 10);
    connection.close();
    await until("the command's tree to be gone", () => !alive(pid));
    const next = await hub.welcomed(1);
    expect(next.all((f) => f.id === id)).toEqual([]);
  });
});

describe("file transfer", () => {
  let connection: HubConnection;
  let work: string;

  beforeAll(async () => {
    const hub = standInHub();
    agent(hub.url);
    connection = await hub.welcomed(0);
    work = tempDir();
  });

  function upload(id: string, path: string, content: Buffer, chunks: Buffer[], declared = { total: content.length, checksum: sha256(content) }): void {
    connection.send({ type: "transfer-begin", id, direction: "upload", path, total: declared.total, checksum: declared.checksum });
    chunks.forEach((chunk, seq) => {
      connection.send({ type: "transfer-chunk", id, seq, chunk: { bytes: chunk.length, base64: chunk.toString("base64") } });
    });
  }

  function split(content: Buffer): Buffer[] {
    const pieces: Buffer[] = [];
    for (let at = 0; at < content.length; at += CHUNK) pieces.push(content.subarray(at, at + CHUNK));
    return pieces;
  }

  const leftovers = (dir: string) => readdirSync(dir).filter((name) => name.endsWith(".part"));

  test("an upload lands whole, moved into place once it verifies, and is acknowledged", async () => {
    const content = randomBytes(CHUNK * 2 + 1234);
    const path = join(work, "landed.bin");
    upload("u1", path, content, split(content));
    connection.send({ type: "transfer-end", id: "u1", total: content.length, checksum: sha256(content) });
    const end = await connection.next((f) => f.id === "u1", "the upload's answer");
    expect(end).toMatchObject({ type: "transfer-end", total: content.length, checksum: sha256(content) });
    expect(sha256(readFileSync(path))).toBe(sha256(content));
    expect(leftovers(work)).toEqual([]);
  });

  test("content that does not match its checksum is refused and nothing is left behind", async () => {
    const content = randomBytes(5000);
    const path = join(work, "torn.bin");
    upload("u2", path, content, split(content), { total: content.length, checksum: sha256("other") });
    connection.send({ type: "transfer-end", id: "u2", total: content.length, checksum: sha256("other") });
    const answer = await connection.next((f) => f.id === "u2", "the integrity error");
    expect(answer).toMatchObject({ type: "error", code: "integrity" });
    expect(existsSync(path)).toBe(false);
    await until("the temp file to go", () => leftovers(work).length === 0);
  });

  test("a chunk out of order fails the upload rather than assembling a gap", async () => {
    const content = randomBytes(CHUNK + 10);
    const tail = split(content)[1] as Buffer;
    connection.send({ type: "transfer-begin", id: "u3", direction: "upload", path: join(work, "gap.bin"), total: content.length, checksum: sha256(content) });
    connection.send({ type: "transfer-chunk", id: "u3", seq: 1, chunk: { bytes: tail.length, base64: tail.toString("base64") } });
    const answer = await connection.next((f) => f.id === "u3", "the out-of-order error");
    expect(answer).toMatchObject({ type: "error", code: "out-of-order" });
    await until("the temp file to go", () => leftovers(work).length === 0);
  });

  test("an upload the hub gives up on is discarded with its temp file, and answers nothing", async () => {
    const content = randomBytes(CHUNK + 10);
    const path = join(work, "abandoned.bin");
    upload("u4", path, content, split(content).slice(0, 1));
    await until("the temp file to appear", () => leftovers(work).length === 1);
    connection.send({ type: "error", id: "u4", code: "aborted", message: "the caller went away" });
    await until("the temp file to go", () => leftovers(work).length === 0);
    const after = await run(connection, "true");
    expect(after.end.type).toBe("exit");
    expect(connection.all((f) => f.id === "u4")).toEqual([]);
    expect(existsSync(path)).toBe(false);
  });

  test("a download answers with the size and checksum, then the file in ordered chunks", async () => {
    const content = randomBytes(CHUNK * 2 + 77);
    const path = join(work, "served.bin");
    writeFileSync(path, content);
    connection.send({ type: "transfer-begin", id: "d1", direction: "download", path, total: null, checksum: null });
    const begin = await connection.next((f) => f.id === "d1" && f.type === "transfer-begin", "the download's begin");
    expect(begin).toMatchObject({ direction: "download", path, total: content.length, checksum: sha256(content) });
    const end = await connection.next((f) => f.id === "d1" && f.type === "transfer-end", "the download's end");
    expect(end).toMatchObject({ total: content.length, checksum: sha256(content) });
    const chunks = connection.all((f) => f.id === "d1" && f.type === "transfer-chunk");
    expect(chunks.map((f) => f.seq)).toEqual([0, 1, 2]);
    expect(chunks.every((f) => bytesOf(f).length <= CHUNK)).toBe(true);
    expect(sha256(Buffer.concat(chunks.map(bytesOf)))).toBe(sha256(content));
  });

  test("a download of a missing file, a directory, or an unreadable file names what went wrong", async () => {
    const locked = join(work, "locked.bin");
    writeFileSync(locked, "secret");
    chmodSync(locked, 0o000);
    const cases: Array<[string, string]> = [
      [join(work, "absent.bin"), "not-found"],
      [work, "is-directory"],
      [locked, "permission"],
    ];
    for (const [index, [path, code]] of cases.entries()) {
      const id = `d-fail-${index}`;
      connection.send({ type: "transfer-begin", id, direction: "download", path, total: null, checksum: null });
      expect(await connection.next((f) => f.id === id, `the ${code} error`)).toMatchObject({ type: "error", code });
    }
  });
});

describe("the PC's controls on a Linux host under WSL", () => {
  let connection: HubConnection;
  let control: string;
  let log: string;
  let fifo: string;

  beforeAll(async () => {
    const windows = tempDir();
    const tools = standInWslpath(tempDir(), windows);
    const powershell = join(tempDir(), "powershell");
    writeFileSync(powershell, "#!/bin/sh\nprintf '%s' 'C:\\Users\\tester\\AppData\\Local'\n", { mode: 0o755 });
    control = join(windows, "c", "Users", "tester", "AppData", "Local", "bmo", "control");
    const scratch = tempDir();
    log = join(scratch, "log");
    fifo = join(scratch, "fifo");
    execFileSync("mkfifo", [fifo]);
    const hub = standInHub();
    wslAgent(hub.url, powershell, { PATH: `${tools}:${process.env.PATH ?? ""}` });
    connection = await hub.welcomed(0);
  });

  const answered = (id: string) => Buffer.concat(connection.all((f) => f.id === id && f.type === "stream-data").map(bytesOf)).toString();

  function say(id: string, line: string, seq: number): void {
    const sent = Buffer.from(line);
    connection.send({ type: "stream-data", id, seq, chunk: { bytes: sent.length, base64: sent.toString("base64") } });
  }

  async function send(id: string, request: string): Promise<void> {
    connection.send({ type: "stream-open", id, port: 7575 });
    await connection.next((f) => f.id === id && f.type === "stream-opened", `${id} opened`);
    say(id, request, 0);
  }

  async function closed(id: string): Promise<string> {
    await connection.next((f) => f.id === id && f.type === "stream-close", `${id} closed`);
    return answered(id);
  }

  async function ask(id: string, request: string): Promise<string> {
    await send(id, request);
    return closed(id);
  }

  // A relay that serves: `hold` is answered once the fifo is written to, `never` not at all, `die` ends it; a
  // live request gets two pictures, and its `act` the last answer.
  function lay(version: string, { mode = 0o755, gate = "" } = {}): void {
    mkdirSync(join(control, version), { recursive: true });
    const script = `#!/bin/sh
[ "$1" = --serve ] || exit 2
echo "${version} up" >> '${log}'
${gate && `read -r go < '${gate}'`}
printf '@@ready\\n'
while IFS= read -r line; do
  number=\${line%% *}
  if [ "$number" = "$line" ]; then echo "${version} left" >> '${log}'; continue; fi
  request=\${line#* }
  echo "${version} got $request" >> '${log}'
  case $request in
    die) exit 1 ;;
    *'"live":"watch"'*) printf '%s {"live":"frame","n":%s}\\n' "$number" 1 "$number" 2 ;;
    *'"live":"seen"'*) ;;
    *'"live":"act"'*) printf '%s {"ok":true}\\n' "$number" ;;
    never) ;;
    hold) (read -r go < '${fifo}'; printf '%s held by ${version}\\n' "$number") & ;;
    *) printf '%s ${version} took %s\\n' "$number" "$request" ;;
  esac
done
wait
echo "${version} ended" >> '${log}'
`;
    writeFileSync(join(control, version, "BMO-Specter-Link.exe"), script, { mode });
  }

  const logged = () => readFileSync(log, "utf8").split("\n").slice(0, -1);
  const use = (version: string) => writeFileSync(join(control, "current.txt"), version);

  async function loggedLine(line: string): Promise<void> {
    await until(`the relay logged ${line}`, () => logged().includes(line));
  }

  test("answers that no engine is there until one is laid, then carries every request to one relay", async () => {
    expect(JSON.parse(await ask("c1", "one\n"))).toMatchObject({ ok: false, code: "engine-absent", did: 0 });

    lay("v2");
    use("v2");
    expect(await Promise.all([ask("c2", "two\n"), ask("c3", "three\n")])).toEqual(["v2 took two\n", "v2 took three\n"]);
    expect(logged().filter((line) => line === "v2 up")).toHaveLength(1);
  });

  test("carries the lines of a live call both ways and closes it at the answer that is not live", async () => {
    const [watch, seen, act] = ['{"live":"watch"}', '{"live":"seen"}', '{"live":"act"}'];
    const pictures = '{"live":"frame","n":1}\n{"live":"frame","n":2}\n';
    // The line behind the request comes in one piece with it and is not lost.
    await send("l1", `${watch}\n${seen}\n`);
    await until("both pictures", () => answered("l1") === pictures);
    say("l1", `${act}\n`, 1);
    expect(await closed("l1")).toBe(`${pictures}{"ok":true}\n`);
    expect(logged().filter((line) => line.startsWith('v2 got {"live"'))).toEqual([watch, seen, act].map((line) => `v2 got ${line}`));
  });

  test("moves to the version current.txt names, letting the relay before it finish and end", async () => {
    await send("c4", "hold\n");
    await loggedLine("v2 got hold");
    await send("c5", "never\n");
    await loggedLine("v2 got never");
    connection.send({ type: "stream-close", id: "c5", reason: "the caller left" });
    await loggedLine("v2 left");

    lay("v3");
    use("v3");
    expect(await ask("c6", "six\n")).toBe("v3 took six\n");
    expect(logged()).not.toContain("v2 ended");
    writeFileSync(fifo, "go\n");
    expect(await closed("c4")).toBe("held by v2\n");
    await loggedLine("v2 ended");
  });

  test("sends nothing again to a relay that died under a request, and starts one for the next", async () => {
    expect(await ask("c7", "die\n")).toBe("");
    expect(await ask("c8", "eight\n")).toBe("v3 took eight\n");
    expect(logged().filter((line) => line === "v3 got die")).toHaveLength(1);
    expect(logged().filter((line) => line === "v3 up")).toHaveLength(2);
  });

  test("sends nothing for a caller that left while its relay was coming up", async () => {
    const gate = `${fifo}-gate`;
    execFileSync("mkfifo", [gate]);
    lay("v5", { gate });
    use("v5");
    await send("c11", "gone\n");
    await loggedLine("v5 up");
    connection.send({ type: "stream-close", id: "c11", reason: "the caller left" });
    // A command's round trip gives the close time to reach the stream before the relay comes up.
    await run(connection, "true");
    writeFileSync(gate, "go\n");
    expect(await ask("c12", "stays\n")).toBe("v5 took stays\n");
    expect(logged()).not.toContain("v5 got gone");
  });

  test("answers that a relay which cannot serve is outdated", async () => {
    mkdirSync(join(control, "v1"), { recursive: true });
    writeFileSync(join(control, "v1", "BMO-Specter-Link.exe"), "#!/bin/sh\nexit 1\n", { mode: 0o755 });
    use("v1");
    expect(JSON.parse(await ask("c9", "nine\n"))).toMatchObject({ ok: false, code: "engine-outdated", did: 0 });
  });

  test("starts a relay that was laid without execute permission", async () => {
    lay("v4", { mode: 0o644 });
    use("v4");
    expect(await ask("c10", "ten\n")).toBe("v4 took ten\n");
  });
});

describe("byte streams", () => {
  const WINDOW = 1024 * 1024;
  let connection: HubConnection;
  let port: StandInPort;
  let silentPort: number;

  beforeAll(async () => {
    port = new StandInPort();
    standInPorts.push(port);
    const vacated = new StandInPort();
    silentPort = vacated.port;
    vacated.stop();
    const hub = standInHub();
    agent(hub.url, { JAKE_STREAM_PORTS: `${port.port},${silentPort}` });
    connection = await hub.welcomed(0);
  });

  const sent = (id: string) => Buffer.concat(connection.all((f) => f.id === id && f.type === "stream-data").map(bytesOf));

  async function open(id: string): Promise<void> {
    connection.send({ type: "stream-open", id, port: port.port });
    await connection.next((f) => f.id === id && f.type === "stream-opened", `${id} opened`);
  }

  test("advertises every port its config allows a stream to reach", () => {
    expect((connection.frames[0] as WireFrame).capabilities).toEqual(["exec:linux", "transfer", `stream:${port.port}`, `stream:${silentPort}`]);
  });

  test("carries bytes both ways, and ends the stream when the port closes its connection", async () => {
    await open("s1");
    const hello = Buffer.from("SSH-2.0-client\r\n");
    connection.send({ type: "stream-data", id: "s1", seq: 0, chunk: { bytes: hello.length, base64: hello.toString("base64") } });
    await until("the bytes at the port", () => port.bytes.equals(hello));
    port.write(Buffer.from("SSH-2.0-server\r\n"));
    await until("the port's bytes at the hub", () => sent("s1").toString() === "SSH-2.0-server\r\n");
    port.end();
    expect(await connection.next((f) => f.id === "s1" && f.type === "stream-close", "the close")).toMatchObject({ reason: "the port closed the connection" });
    await until("the port to see its connection closed", () => port.closed === 1);
  });

  test("sends no more than the window until an ack reopens it, and acknowledges what it wrote in batches", async () => {
    const closedBefore = port.closed;
    await open("s2");
    const content = randomBytes(2 * WINDOW);
    port.write(content);
    await until("a window's worth", () => sent("s2").length >= WINDOW);
    expect((await run(connection, "true")).end.type).toBe("exit");
    expect(sent("s2").length).toBe(WINDOW);
    connection.send({ type: "stream-ack", id: "s2", bytes: WINDOW });
    await until("the rest", () => sent("s2").length === content.length);
    expect(sent("s2").equals(content)).toBe(true);
    expect(connection.all((f) => f.id === "s2" && f.type === "stream-data").every((f) => bytesOf(f).length <= 64 * 1024)).toBe(true);

    const piece = randomBytes(64 * 1024);
    for (let seq = 0; seq < 5; seq += 1) {
      connection.send({ type: "stream-data", id: "s2", seq, chunk: { bytes: piece.length, base64: piece.toString("base64") } });
    }
    expect(await connection.next((f) => f.id === "s2" && f.type === "stream-ack", "the ack")).toMatchObject({ bytes: 4 * piece.length });

    connection.send({ type: "stream-close", id: "s2", reason: "the caller closed the stream" });
    await until("the port's connection to close", () => port.closed === closedBefore + 1);
  });

  test("refuses a port its config does not allow, and names a port nothing answers on", async () => {
    connection.send({ type: "stream-open", id: "s3", port: 9 });
    expect(await connection.next((f) => f.id === "s3", "the refusal")).toMatchObject({ type: "error", code: "port-not-allowed" });
    connection.send({ type: "stream-open", id: "s4", port: silentPort });
    expect(await connection.next((f) => f.id === "s4", "the failure")).toMatchObject({ type: "error", code: "connect-failed" });
  });
});

describe("streams back", () => {
  let connection: HubConnection;
  let listenPort: number;

  beforeAll(async () => {
    const vacated = new StandInPort();
    listenPort = vacated.port;
    vacated.stop();
    const hub = standInHub();
    agent(hub.url, { JAKE_LISTEN_PORTS: `${listenPort}` });
    connection = await hub.welcomed(0);
  });

  test("advertises every port its config lets it listen on", () => {
    expect((connection.frames[0] as WireFrame).capabilities).toContain(`listen:${listenPort}`);
  });

  test("listens at its loopback, keeps a listen asked for again, and carries an accepted connection back as a stream of its own", async () => {
    connection.send({ type: "listen", id: "l1", port: listenPort });
    await connection.next((f) => f.id === "l1" && f.type === "listening", "the listen");
    connection.send({ type: "listen", id: "l1", port: listenPort });
    await connection.next((f) => f.id === "l1" && f.type === "listening", "the listen kept as it stands");
    expect(connection.all((f) => f.id === "l1" && f.type === "error")).toEqual([]);
    const client = await Bun.connect({ hostname: "127.0.0.1", port: listenPort, socket: { data() {} } });
    const accept = await connection.next((f) => f.type === "stream-accept", "the accept");
    expect(accept).toMatchObject({ listen: "l1" });
    const hello = Buffer.from("tool call");
    client.write(hello);
    const id = accept.id as string;
    await until("the client's bytes at the hub", () =>
      Buffer.concat(connection.all((f) => f.id === id && f.type === "stream-data").map(bytesOf)).equals(hello)
    );
    client.end();
    await connection.next((f) => f.id === id && f.type === "stream-close", "the close");
  });

  test("writes a target's answer the hub closes the stream right after, before closing the connection", async () => {
    let heard = Buffer.alloc(0);
    let ended = false;
    await Bun.connect({
      hostname: "127.0.0.1",
      port: listenPort,
      socket: {
        data(_socket, data) {
          heard = Buffer.concat([heard, data]);
        },
        close() {
          ended = true;
        },
      },
    });
    const id = (await connection.next((f) => f.type === "stream-accept", "the accept")).id as string;
    const answer = Buffer.from("HTTP/1.1 204 \r\n\r\n");
    connection.send({ type: "stream-data", id, seq: 0, chunk: { bytes: answer.length, base64: answer.toString("base64") } });
    connection.send({ type: "stream-close", id, reason: "the caller closed the stream" });
    await until("the connection to close", () => ended);
    expect(heard.equals(answer)).toBe(true);
  });

  test("stops a listen and binds the port again for a listen asked for at once", async () => {
    connection.send({ type: "unlisten", id: "l1" });
    connection.send({ type: "listen", id: "l2", port: listenPort });
    expect(await connection.next((f) => f.id === "l2", "the second listen")).toMatchObject({ type: "listening" });
    connection.send({ type: "unlisten", id: "l2" });
  });

  test("refuses to listen on a port its config does not allow", async () => {
    connection.send({ type: "listen", id: "l9", port: 9 });
    expect(await connection.next((f) => f.id === "l9", "the refusal")).toMatchObject({ type: "error", code: "port-not-allowed" });
  });
});

describe("leaving", () => {
  // A hub sends a leave to a welcomed agent, and in the welcome's place to a hello under a revoked name.
  test.each([
    ["once welcomed", true],
    ["in answer to the hello", false],
  ])("a leave %s stops the agent, hands its removal to a detached systemd unit, and exits", async (_when, welcome) => {
    const home = tempDir();
    const bin = join(home, "bin");
    mkdirSync(bin);
    const record = join(home, "systemd-run.args");
    writeFileSync(join(bin, "systemd-run"), `#!/bin/sh\nprintf '%s\\n' "$@" > '${record}'\n`, { mode: 0o755 });

    const hub = standInHub();
    const leaving = agent(hub.url, { PATH: `${bin}:${process.env.PATH ?? ""}` }, home);
    const connection = welcome ? await hub.welcomed(0) : await hub.connection(0);
    connection.send({ type: "leave" });
    expect(await leaving.exited).toBe(0);
    await until("the teardown to be handed off", () => existsSync(record));

    const args = readFileSync(record, "utf8");
    const dataDir = join(home, ".local", "share", "jake");
    expect(args.startsWith("--user\n--collect\n--unit\njake-depart\n/bin/sh\n-c\n")).toBe(true);
    expect(args).toContain("systemctl --user disable --now jake-agent.service");
    expect(args).toContain(`rm -rf '${dataDir}'`);
  });

  test("the uninstaller's leave notice says hello, sends a leave once welcomed, takes a revoked name's leave as told, and exits; a refusal fails it", async () => {
    const hub = standInHub();
    const notice = (secret: string) => {
      const home = tempDir();
      return Bun.spawn([...AGENT_COMMAND, "--leave"], {
        cwd: home,
        env: { PATH: process.env.PATH ?? "", HOME: home, JAKE_HUB_URL: hub.url, JAKE_SECRET: secret, JAKE_AGENT_NAME: "box" },
        stdin: "ignore",
        stdout: "ignore",
        stderr: "pipe",
      });
    };
    ensureAgentBuilt();

    const told = notice(SECRET);
    const connection = await hub.welcomed(0);
    await connection.next((f) => f.type === "leave", "the leave notice");
    expect(await told.exited).toBe(0);

    // A hub that answers the hello with a leave has recorded the departure itself, and is sent nothing.
    const revoked = notice(SECRET);
    const answered = await hub.connection(1);
    answered.send({ type: "leave" });
    expect(await revoked.exited).toBe(0);
    expect(answered.frames.map((f) => f.type)).toEqual(["hello"]);

    const refused = notice("wrong-secret");
    expect(await refused.exited).not.toBe(0);
    expect(await new Response(refused.stderr).text()).toContain("refused");
  });
});

// An installed agent in a temporary home: the built executable copied where the install puts it, beside an
// agent.env naming `name`, its user unit file, and a stand-in service manager that records every call.
function installedAgent(hubUrl: string, name: string): { home: string; data: string; unit: string; calls: string; env: Record<string, string> } {
  ensureAgentBuilt();
  const home = tempDir();
  const data = join(home, ".local", "share", "jake");
  mkdirSync(data, { recursive: true });
  copyFileSync(AGENT_COMMAND[0], join(data, "jake"));
  chmodSync(join(data, "jake"), 0o755);
  writeFileSync(join(data, "agent.env"), `JAKE_HUB_URL=${hubUrl}\nJAKE_SECRET=${SECRET}\nJAKE_AGENT_NAME=${name}\n`);
  writeFileSync(join(data, "uninstall.sh"), "#!/bin/sh\n");
  const unit = join(home, ".config", "systemd", "user", "jake-agent.service");
  mkdirSync(join(unit, ".."), { recursive: true });
  writeFileSync(unit, "[Unit]\n");
  const stubs = join(home, "stubs");
  mkdirSync(stubs);
  const calls = join(home, "systemctl.calls");
  writeFileSync(join(stubs, "systemctl"), `#!/bin/sh\necho "$*" >> "${calls}"\n`, { mode: 0o755 });
  return { home, data, unit, calls, env: { PATH: `${stubs}:${process.env.PATH ?? ""}`, HOME: home } };
}

async function uninstallAt(at: ReturnType<typeof installedAgent>, args: string[], input = ""): Promise<{ code: number; stdout: string; stderr: string }> {
  const proc = Bun.spawn([join(at.data, "jake"), "uninstall", ...args], {
    cwd: at.home,
    env: at.env,
    stdin: new Blob([input]),
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()]);
  return { code: await proc.exited, stdout, stderr };
}

describe("the agent's uninstall command", () => {
  test("named for another agent than the install's own, it refuses naming the one found and touches nothing", async () => {
    const at = installedAgent(unservedHub().url, "u64");
    const { code, stderr } = await uninstallAt(at, ["--name", "u63", "--yes"]);
    expect(code).toBe(1);
    expect(stderr).toContain(`the Jake install in ${at.data} is u64's, not u63's, so nothing is removed`);
    expect(existsSync(join(at.data, "jake"))).toBe(true);
    expect(existsSync(at.unit)).toBe(true);
    expect(existsSync(at.calls)).toBe(false);
  });

  test("named for no agent, it says which it is about to remove and goes on only once that is confirmed", async () => {
    const at = installedAgent(unservedHub().url, "u64");
    const declined = await uninstallAt(at, [], "n\n");
    expect(declined.code).toBe(1);
    expect(declined.stdout).toContain(`Remove the Jake agent u64, installed in ${at.data}? [y/N]`);
    expect(declined.stderr).toContain("u64 was not removed");
    const unanswered = await uninstallAt(at, []);
    expect(unanswered.code).toBe(1);
    expect(existsSync(join(at.data, "jake"))).toBe(true);
    expect(existsSync(at.calls)).toBe(false);

    const confirmed = await uninstallAt(at, [], "y\n");
    expect(confirmed.code).toBe(0);
    expect(confirmed.stdout).toContain("! the hub was not told of the leave");
    expect(confirmed.stdout).toContain("Removed u64.");
    expect(existsSync(join(at.data, "jake"))).toBe(false);
  });

  test("its own agent's, it stops the unit, tells the hub, removes the unit and the layout, and keeps the config", async () => {
    const hub = standInHub();
    const at = installedAgent(hub.url, "u63");
    const running = uninstallAt(at, ["--name", "u63"]);
    const connection = await hub.welcomed(0);
    await connection.next((f) => f.type === "leave", "the leave notice");
    const { code, stdout } = await running;
    expect(code).toBe(0);
    expect(stdout).toContain("the hub was told u63 has left");
    expect(readFileSync(at.calls, "utf8")).toBe("--user disable --now jake-agent.service\n--user daemon-reload\n");
    expect(existsSync(at.unit)).toBe(false);
    expect(readdirSync(at.data).sort()).toEqual(["agent.env", "agent.log", "instance"]);
  });

  test("with --remove-config, it leaves nothing behind", async () => {
    const at = installedAgent(unservedHub().url, "u63");
    const { code, stdout } = await uninstallAt(at, ["--yes", "--remove-config"]);
    expect(code).toBe(0);
    expect(stdout).toContain("Removed u63. Nothing is left behind.");
    expect(existsSync(at.data)).toBe(false);
  });
});
