// One `udb _studio-session` process: requests go in as lines of JSON, one at a time, and
// each is answered by one line. The process holds the database connections; connection
// URLs never reach this file.

/** The most requests waiting on one bridge before a new one is refused. */
export const MAX_QUEUED = 32;
/** How long one request may run before its process is stopped. */
export const TIMEOUT_MS = 120_000;

export class Bridge {
  private process?: ReturnType<typeof Bun.spawn>;
  private reader?: ReadableStreamDefaultReader<Uint8Array>;
  private buffered = "";
  private tail: Promise<unknown> = Promise.resolve();
  private queued = 0;
  private decoder = new TextDecoder();

  constructor(
    private command: string[],
    private timeoutMs = TIMEOUT_MS,
  ) {}

  /** Sends one request object and resolves with the reply line. */
  request(body: Record<string, unknown>): Promise<string> {
    if (this.queued >= MAX_QUEUED)
      return Promise.reject(
        Error("Studio is busy. Wait for running requests to finish."),
      );
    this.queued++;
    // Counted down before the caller hears back, so a caller may ask again at once.
    const run = this.tail
      .then(() => this.exchange(body))
      .finally(() => this.queued--);
    this.tail = run.catch(() => {});
    return run;
  }

  private async exchange(body: Record<string, unknown>): Promise<string> {
    if (!this.process || this.process.exitCode !== null) this.start();
    const process = this.process!;
    const timer = setTimeout(() => process.kill(), this.timeoutMs);
    try {
      const stdin = process.stdin as import("bun").FileSink;
      stdin.write(JSON.stringify(body) + "\n");
      await stdin.flush();
      while (!this.buffered.includes("\n")) {
        const { value, done } = await this.reader!.read();
        if (done) throw Error("The database process stopped before answering.");
        this.buffered += this.decoder.decode(value, { stream: true });
      }
      const end = this.buffered.indexOf("\n");
      const line = this.buffered.slice(0, end);
      this.buffered = this.buffered.slice(end + 1);
      return line;
    } catch (error) {
      // A half-read reply would answer the next request; start over instead.
      this.stop();
      throw error;
    } finally {
      clearTimeout(timer);
    }
  }

  private start() {
    this.process = Bun.spawn(this.command, {
      stdin: "pipe",
      stdout: "pipe",
      stderr: "inherit",
    });
    this.reader = (
      this.process.stdout as ReadableStream<Uint8Array>
    ).getReader();
    this.buffered = "";
  }

  private stop() {
    this.process?.kill();
    this.process = undefined;
    this.reader = undefined;
  }

  dispose() {
    this.stop();
  }
}
