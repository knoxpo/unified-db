// Output helpers shared by every step. go/show.go has the same two.

/** One line of output: `label: a, b, c`. */
export const show = (label: string, ...values: unknown[]) => console.log(`${label}: ${values.map(String).join(", ")}`);

/** "accepted", or PostgreSQL's own message as the Go client reports it. */
export async function refused(work: Promise<unknown>) {
  try {
    await work;
    return "accepted";
  } catch (error) {
    const message = (error as Error).message;
    return /^\w+: (.*) \(SQLSTATE \w+\)$/s.exec(message)?.[1] ?? message;
  }
}

export const names = (found: { name: string }[]) => found.map((r) => r.name);
