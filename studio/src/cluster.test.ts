import { expect, test } from "bun:test";
import { headline, lag, verdict } from "./cluster";
import type { ClusterStatus } from "./types";

const status: ClusterStatus = {
  role: "primary",
  position: "0/5A3C1D8",
  visible: true,
  synchronous_commit: "remote_apply",
  synchronous_standby_names: "ANY 1 (eu, us)",
  standbys: [
    {
      name: "eu",
      state: "streaming",
      sync: "quorum",
      lag_bytes: 1200,
      write_lag_seconds: 0.01,
      flush_lag_seconds: 0.02,
      replay_lag_seconds: 0.04,
      slot: "eu",
      within_lag: true,
      routed: true,
      declared: true,
      connected: true,
    },
    {
      name: "dr",
      state: "",
      sync: "",
      lag_bytes: null,
      write_lag_seconds: null,
      flush_lag_seconds: null,
      replay_lag_seconds: null,
      slot: null,
      within_lag: null,
      routed: false,
      declared: true,
      connected: false,
    },
  ],
  slots: [],
  settings: [],
  publications: [],
  receiver: null,
  replay_age_seconds: null,
  drift: [
    { what: "standby dr", problem: "not connected", kind: "standby" },
    { what: "standby dr", problem: "no slot", kind: "standby" },
  ],
};

test("the panel words the reading and decides nothing itself", () => {
  expect(headline(status)).toBe(
    "primary at 0/5A3C1D8 · synchronous ANY 1 (eu, us) · commit remote_apply",
  );
  expect(
    headline({
      ...status,
      role: "standby",
      position: null,
      visible: false,
      synchronous_standby_names: "",
    }),
  ).toBe(
    "standby · commit remote_apply · other sessions are not visible to this role",
  );
  // Every difference udb found for a thing is shown; a thing with none is ok.
  expect(verdict(status, "standby eu")).toBe("ok");
  expect(verdict(status, "standby dr")).toBe("not connected; no slot");
  const bytes = (n: number) => `${n} B`;
  expect(lag(status.standbys[0], bytes)).toBe("1200 B / 0.04s");
  expect(lag(status.standbys[1], bytes)).toBe("—");
});
