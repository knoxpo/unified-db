// What the Monitor's Cluster panel says about a reading. The reading itself, and every
// comparison with the schema's `cluster` block, is made by `udb`: nothing here decides what
// differs, it only words what the reading holds.
import type { ClusterStatus } from "./types";

/** `primary at 0/5A3C1D8 · synchronous any 1 (eu, us) · commit remote_apply`. */
export function headline(status: ClusterStatus): string {
  const parts = [
    status.position ? `${status.role} at ${status.position}` : status.role,
  ];
  if (status.synchronous_standby_names)
    parts.push(`synchronous ${status.synchronous_standby_names}`);
  if (status.synchronous_commit)
    parts.push(`commit ${status.synchronous_commit}`);
  if (!status.visible)
    parts.push("other sessions are not visible to this role");
  return parts.join(" · ");
}

/** What the reading says is wrong with one thing (`standby eu`, `slot old`), or `ok`. */
export function verdict(status: ClusterStatus, what: string): string {
  const found = status.drift
    .filter((d) => d.what === what)
    .map((d) => d.problem);
  return found.length > 0 ? found.join("; ") : "ok";
}

/** A standby's lag as `1.2 kB / 0.04s`, with what the server reports of it. */
export function lag(
  standby: ClusterStatus["standbys"][number],
  bytes: (n: number) => string,
): string {
  const parts = [];
  if (standby.lag_bytes !== null) parts.push(bytes(standby.lag_bytes));
  if (standby.replay_lag_seconds !== null)
    parts.push(`${standby.replay_lag_seconds.toFixed(2)}s`);
  return parts.join(" / ") || "—";
}
