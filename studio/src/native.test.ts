import { expect, test } from "bun:test";
import { nativeData, NativeRequestError, resourceNumbers } from "./native";
const failure = (code?: string, unknown?: boolean) => ({
  ok: false,
  error: "server failure",
  error_code: code,
  unknown_outcome: unknown,
  request_id: "retained-id",
  elapsed_ms: 0,
  kind: "Error",
});
test("known transaction failures retain their code and unknown outcomes remain uncertain", () => {
  for (const code of ["SnapshotExpired", "Conflict", "NotFound"]) {
    try {
      nativeData(failure(code, false));
      throw Error("must reject");
    } catch (error) {
      expect(error).toBeInstanceOf(NativeRequestError);
      expect((error as NativeRequestError).unknown).toBe(false);
      expect((error as NativeRequestError).code).toBe(code);
      expect(String(error)).toContain("retained-id");
    }
  }
  for (const response of [
    failure(),
    failure("CommitUnknown", true),
    failure("StorageUnavailable", true),
  ]) {
    expect(() => nativeData(response)).toThrow(NativeRequestError);
    const error = new NativeRequestError(response);
    expect(error.unknown).toBe(true);
  }
});
test("native payload keeps exact counters, tagged nulls, and reserved JSON keys", () => {
  const value = nativeData({
    ok: true,
    request_id: "a",
    elapsed_ms: 0,
    kind: "Record",
    data_raw:
      '{"row":{"id":{"Int":9007199254740993},"doc":{"Json":{"$serde_json::private::Number":"literal","n":9007199254740993}},"sql":"Null","json":{"Json":null}}}',
  });
  expect(String(value.row.id.Int)).toBe("9007199254740993");
  expect(value.row.doc.Json["$serde_json::private::Number"]).toBe("literal");
  expect(value.row.sql).toBe("Null");
  expect(value.row.json.Json).toBeNull();
  expect(resourceNumbers(value).row.id.Int).toBe("9007199254740993");
  expect(
    nativeData({
      ok: true,
      request_id: "boolean-result",
      elapsed_ms: 0,
      kind: "Value",
      data_raw: '{"Bool":false}',
    }),
  ).toEqual({ Bool: false });
});

test("transport errors retain the request ID once", () => {
  const error = new NativeRequestError({
    ...failure(),
    error: "request outcome unknown; reconcile request retained-id",
  });
  expect(error.message.match(/retained-id/g)?.length).toBe(1);
  expect(error.unknown).toBe(true);
});
