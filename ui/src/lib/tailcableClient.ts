import process, { type ChildProcess } from "process";
import type {
  AttachSlotRequest,
  DoctorReport,
  LocalAttachmentInfo,
  LocalUsbDeviceInfo,
  MeshPeer,
  NodeStartConfig,
  SharedSlotInfo,
  SharePortRequest,
  StatusPayload,
  UpStartedInfo,
} from "./types";

export interface DaemonProcessHandle {
  pid: number;
  stop: () => void;
}

export interface DaemonCallbacks {
  onLog: (line: string, stream: "stdout" | "stderr") => void;
  onStartupInfo: (info: UpStartedInfo) => void;
  onExit: (code: number | null, signal: string | null) => void;
}

export interface TailCableBridge {
  getResolvedBinary(): string | null;
  setCustomBinaryPath(path: string): void;
  setIpcEndpoint(endpoint: string): void;
  doctor(): Promise<DoctorReport[]>;
  listLocal(): Promise<LocalUsbDeviceInfo[]>;
  status(): Promise<StatusPayload | null>;
  peers(): Promise<MeshPeer[]>;
  remoteList(peer: string): Promise<SharedSlotInfo[]>;
  sharePort(req: SharePortRequest): Promise<SharedSlotInfo>;
  unshare(slotId: string): Promise<void>;
  attach(req: AttachSlotRequest): Promise<LocalAttachmentInfo>;
  detach(attachmentId: string): Promise<void>;
  down(): Promise<void>;
  spawnDaemon(cfg: NodeStartConfig, callbacks: DaemonCallbacks): Promise<DaemonProcessHandle>;
}

interface ExecResult {
  code: number | null;
  signal: string | null;
  stdout: string;
  stderr: string;
}

export interface BinaryCandidate {
  command: string;
  explicit: boolean;
}

export function getBinaryCandidates(
  customPath: string,
  targetPlatform: string = process.platform,
  envBinOverride?: string | null,
): BinaryCandidate[] {
  const isWin = targetPlatform === "windows";
  const binName = isWin ? "tailcable.exe" : "tailcable";
  const candidates: BinaryCandidate[] = [];
  const seen = new Set<string>();

  const push = (command: string, explicit: boolean) => {
    const trimmed = command.trim();
    if (!trimmed || seen.has(trimmed)) return;
    seen.add(trimmed);
    candidates.push({ command: trimmed, explicit });
  };

  if (customPath.trim()) {
    push(customPath, true);
  }

  const envBin = (envBinOverride ?? process.env?.TAILCABLE_BIN ?? "").trim();
  if (envBin) {
    push(envBin, true);
  }

  // Official NSH bundled helper binary (`nsh/assets/@tailcable/tailcable(.exe)`).
  push(`asset:/@tailcable/${binName}`, false);

  // On Windows, `tailcable.exe` resolves sibling binaries beside `tailcable-ui.exe`
  // via CreateProcessW search order as well as %PATH%, before bare `tailcable`.
  if (isWin) {
    push("tailcable.exe", false);
  }
  push("tailcable", false);

  return candidates;
}

function isNotFoundError(err: unknown): boolean {
  if (!err || typeof err !== "object") return false;
  const code = (err as { code?: unknown }).code;
  if (code === "ENOENT") return true;
  const msg = String((err as { message?: unknown }).message ?? "").toLowerCase();
  return msg.includes("enoent") || msg.includes("not found") || msg.includes("no such file");
}

function isAccessDeniedError(err: unknown): boolean {
  if (!err || typeof err !== "object") return false;
  const code = (err as { code?: unknown }).code;
  if (code === "ERR_ACCESS_DENIED") return true;
  const msg = String((err as { message?: unknown }).message ?? "");
  return msg.includes("ERR_ACCESS_DENIED");
}

export function extractHttpsUrl(line: string): string | null {
  const urlMatch = line.match(/https?:\/\/[^\s"'<>]+/i);
  if (!urlMatch) return null;
  const cleaned = urlMatch[0].replace(/[).,;:!?\]}]+$/g, "");
  return /^https?:\/\/[^/\s]+/i.test(cleaned) ? cleaned : null;
}

function extractErrorMessage(stderr: string, stdout: string, fallback: string): string {
  const text = (stderr || stdout).trim();
  if (!text) return fallback;
  const lines = text.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
  const first = lines[0] ?? fallback;
  return first.replace(/^error:\s*/i, "");
}

function tryParseJson<T>(raw: string): T | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    return JSON.parse(trimmed) as T;
  } catch {
    const startObj = trimmed.indexOf("{");
    const startArr = trimmed.indexOf("[");
    let start = -1;
    if (startObj >= 0 && startArr >= 0) start = Math.min(startObj, startArr);
    else start = Math.max(startObj, startArr);
    if (start > 0) {
      try {
        return JSON.parse(trimmed.slice(start)) as T;
      } catch {
        return null;
      }
    }
    return null;
  }
}

function parseValidPort(raw: string): string | null {
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const n = Number(trimmed);
  if (!Number.isInteger(n) || n < 1 || n > 65535) return null;
  return String(n);
}

export class ProcessTailCableBridge implements TailCableBridge {
  private customPath = "";
  private ipcEndpoint = "";
  private resolvedBin: string | null = null;
  private activeChild: ChildProcess | null = null;

  getResolvedBinary(): string | null {
    return this.resolvedBin;
  }

  setCustomBinaryPath(path: string): void {
    const trimmed = path.trim();
    if (trimmed !== this.customPath) {
      this.customPath = trimmed;
      this.resolvedBin = null;
    }
  }

  setIpcEndpoint(endpoint: string): void {
    this.ipcEndpoint = endpoint.trim();
  }

  private withGlobalArgs(args: string[]): string[] {
    if (this.ipcEndpoint) {
      return ["--ipc", this.ipcEndpoint, ...args];
    }
    return args;
  }

  private async exec(args: string[], timeoutMs = 15_000): Promise<ExecResult> {
    const fullArgs = this.withGlobalArgs(args);

    if (this.resolvedBin) {
      try {
        const res = await process.run(this.resolvedBin, fullArgs, { timeoutMs });
        return {
          code: res.code ?? null,
          signal: res.signal ?? null,
          stdout: res.stdout ?? "",
          stderr: res.stderr ?? "",
        };
      } catch (err) {
        if (!isNotFoundError(err)) throw err;
        this.resolvedBin = null;
      }
    }

    const candidates = getBinaryCandidates(this.customPath);
    let lastError: unknown = null;
    let deniedCount = 0;

    for (const candidate of candidates) {
      try {
        const res = await process.run(candidate.command, fullArgs, { timeoutMs });
        this.resolvedBin = candidate.command;
        return {
          code: res.code ?? null,
          signal: res.signal ?? null,
          stdout: res.stdout ?? "",
          stderr: res.stderr ?? "",
        };
      } catch (err) {
        lastError = err;
        if (isAccessDeniedError(err)) {
          deniedCount += 1;
          if (candidate.explicit) {
            throw new Error(
              `Permission denied executing '${candidate.command}' (ERR_ACCESS_DENIED). ` +
                `Grant it in nsh.json capabilities.process.execute or clear the custom CLI path to use bundled tailcable.`,
            );
          }
          continue;
        }
        if (!isNotFoundError(err)) {
          throw err;
        }
      }
    }

    const triedNames = candidates.map((c) => c.command).join(", ");
    if (deniedCount === candidates.length) {
      throw new Error(
        `Process execution denied by NSH sandbox for all CLI candidates (${triedNames}). ` +
          `Verify capabilities.process.execute in nsh.json.`,
      );
    }

    throw new Error(
      `Could not find 'tailcable' CLI binary (tried ${triedNames}). ` +
        `Place tailcable in PATH or set its path in Settings.` +
        (lastError instanceof Error ? ` (${lastError.message})` : ""),
    );
  }

  async doctor(): Promise<DoctorReport[]> {
    const res = await this.exec(["--json", "doctor"], 12_000);
    const parsed = tryParseJson<DoctorReport[]>(res.stdout);
    if (Array.isArray(parsed)) {
      return parsed;
    }
    throw new Error(extractErrorMessage(res.stderr, res.stdout, "Failed to parse doctor output"));
  }

  async listLocal(): Promise<LocalUsbDeviceInfo[]> {
    const res = await this.exec(["--json", "list"], 10_000);
    const parsed = tryParseJson<LocalUsbDeviceInfo[]>(res.stdout);
    if (res.code === 0 && Array.isArray(parsed)) {
      return parsed;
    }
    throw new Error(extractErrorMessage(res.stderr, res.stdout, "Failed to list local USB devices"));
  }

  async status(): Promise<StatusPayload | null> {
    const res = await this.exec(["--json", "status"], 6_000);
    if (res.code !== 0) {
      const msg = (res.stderr || res.stdout).toLowerCase();
      if (
        msg.includes("failed to connect") ||
        msg.includes("connection refused") ||
        msg.includes("no such file") ||
        msg.includes("tailcable up")
      ) {
        return null;
      }
      throw new Error(extractErrorMessage(res.stderr, res.stdout, "Failed to query daemon status"));
    }
    const parsed = tryParseJson<StatusPayload>(res.stdout);
    if (!parsed) {
      throw new Error("Daemon returned invalid JSON for status");
    }
    return parsed;
  }

  async peers(): Promise<MeshPeer[]> {
    const res = await this.exec(["--json", "peers"], 6_000);
    if (res.code !== 0) {
      return [];
    }
    const parsed = tryParseJson<MeshPeer[]>(res.stdout);
    return Array.isArray(parsed) ? parsed : [];
  }

  async remoteList(peer: string): Promise<SharedSlotInfo[]> {
    const res = await this.exec(["--json", "remote", "list", peer], 10_000);
    if (res.code !== 0) {
      throw new Error(
        extractErrorMessage(res.stderr, res.stdout, `Failed to list shared slots on ${peer}`),
      );
    }
    const parsed = tryParseJson<SharedSlotInfo[]>(res.stdout);
    if (!Array.isArray(parsed)) {
      throw new Error(`Invalid JSON returned by remote list for ${peer}`);
    }
    return parsed;
  }

  async sharePort(req: SharePortRequest): Promise<SharedSlotInfo> {
    const args = ["--json", "share", "--port", req.port];
    if (req.slotId && req.slotId.trim()) {
      args.push("--slot-id", req.slotId.trim());
    }
    const allowPeers = req.allowPeers.map((s) => s.trim()).filter(Boolean);
    if (allowPeers.length > 0) {
      args.push("--allow", allowPeers.join(","));
    }
    const allowTags = req.allowTags.map((s) => s.trim()).filter(Boolean);
    if (allowTags.length > 0) {
      args.push("--allow-tag", allowTags.join(","));
    }
    if (!req.exclusive) {
      args.push("--non-exclusive");
    }

    const res = await this.exec(args, 10_000);
    if (res.code !== 0) {
      throw new Error(extractErrorMessage(res.stderr, res.stdout, `Failed to share port ${req.port}`));
    }
    const parsed = tryParseJson<SharedSlotInfo>(res.stdout);
    if (!parsed) {
      throw new Error("Invalid JSON returned by share command");
    }
    return parsed;
  }

  async unshare(slotId: string): Promise<void> {
    const res = await this.exec(["--json", "unshare", slotId], 10_000);
    if (res.code !== 0) {
      throw new Error(extractErrorMessage(res.stderr, res.stdout, `Failed to unshare ${slotId}`));
    }
  }

  async attach(req: AttachSlotRequest): Promise<LocalAttachmentInfo> {
    const target = `${req.peer}/${req.slotId}`;
    const args = ["--json", "attach", target, req.sticky ? "--sticky" : "--no-sticky"];
    const res = await this.exec(args, 15_000);
    if (res.code !== 0) {
      throw new Error(extractErrorMessage(res.stderr, res.stdout, `Failed to attach ${target}`));
    }
    const parsed = tryParseJson<LocalAttachmentInfo>(res.stdout);
    if (!parsed) {
      throw new Error("Invalid JSON returned by attach command");
    }
    return parsed;
  }

  async detach(attachmentId: string): Promise<void> {
    const res = await this.exec(["--json", "detach", attachmentId], 10_000);
    if (res.code !== 0) {
      throw new Error(extractErrorMessage(res.stderr, res.stdout, `Failed to detach ${attachmentId}`));
    }
  }

  async down(): Promise<void> {
    try {
      const res = await this.exec(["--json", "down"], 6_000);
      if (res.code !== 0 && !this.activeChild) {
        throw new Error(extractErrorMessage(res.stderr, res.stdout, "Failed to stop daemon"));
      }
    } finally {
      if (this.activeChild) {
        try {
          this.activeChild.kill();
        } catch {
          // Process may have already exited via IPC shutdown.
        }
        this.activeChild = null;
      }
    }
  }

  async spawnDaemon(
    cfg: NodeStartConfig,
    callbacks: DaemonCallbacks,
  ): Promise<DaemonProcessHandle> {
    if (this.activeChild) {
      try {
        this.activeChild.kill();
      } catch {
        // Ignore stale handle cleanup error.
      }
      this.activeChild = null;
    }

    if (!this.resolvedBin) {
      await this.exec(["--version"], 5_000);
    }
    const bin = this.resolvedBin ?? "tailcable";

    const args = this.withGlobalArgs(["--json", "up"]);
    if (cfg.hostname.trim()) {
      args.push("--hostname", cfg.hostname.trim());
    }
    if (cfg.controlMode === "headscale" && cfg.controlUrl.trim()) {
      args.push("--control-url", cfg.controlUrl.trim());
    }
    if (cfg.authKey.trim()) {
      args.push("--auth-key", cfg.authKey.trim());
    }
    if (cfg.ephemeral) {
      args.push("--ephemeral");
    }
    if (cfg.noVhci) {
      args.push("--no-vhci");
    }
    const controlPort = parseValidPort(cfg.controlPort);
    if (controlPort && controlPort !== "32410") {
      args.push("--control-port", controlPort);
    }
    const dataPort = parseValidPort(cfg.dataPort);
    if (dataPort && dataPort !== "32400") {
      args.push("--data-port", dataPort);
    }

    const child = process.spawn(bin, args, { lines: true });
    this.activeChild = child;

    let jsonBuf = "";
    let depth = 0;

    child.on("stdout", (line) => {
      callbacks.onLog(line, "stdout");
      const trimmed = line.trim();
      if (depth === 0 && trimmed.startsWith("{")) {
        jsonBuf = trimmed;
      } else if (depth > 0) {
        jsonBuf += `\n${trimmed}`;
      }

      if (jsonBuf) {
        for (const ch of trimmed) {
          if (ch === "{") depth += 1;
          else if (ch === "}") depth -= 1;
        }
        if (depth <= 0) {
          const parsed = tryParseJson<UpStartedInfo>(jsonBuf);
          jsonBuf = "";
          depth = 0;
          if (parsed && parsed.status) {
            callbacks.onStartupInfo(parsed);
          }
        }
      }
    });

    child.on("stderr", (line) => {
      callbacks.onLog(line, "stderr");
      const url = extractHttpsUrl(line);
      if (url && line.toLowerCase().includes("login")) {
        callbacks.onStartupInfo({
          status: "needs_login",
          online: false,
          auth_url: url,
        });
      }
    });

    child.on("exit", (res) => {
      if (this.activeChild === child) {
        this.activeChild = null;
      }
      callbacks.onExit(res.code ?? null, res.signal ?? null);
    });

    return {
      pid: child.pid,
      stop: () => {
        try {
          child.kill();
        } catch {
          // Already exited.
        }
        if (this.activeChild === child) {
          this.activeChild = null;
        }
      },
    };
  }
}
