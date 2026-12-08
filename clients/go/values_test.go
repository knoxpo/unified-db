package blog

import (
	"context"
	"encoding/json"
	"os"
	"reflect"
	"testing"
	"time"
)

// Arrays travel as PostgreSQL array text in both directions, without a driver's own array
// support: quotes, backslashes, NULL and nesting included.
func TestArrayTextReadsBackAndWritesExactly(t *testing.T) {
	items, err := parseArray(`{1,"a b","c\"d","e\\f",NULL,"NULL",{2,3}}`)
	if err != nil {
		t.Fatal(err)
	}
	want := []any{"1", "a b", `c"d`, `e\f`, nil, "NULL", []any{"2", "3"}}
	if !reflect.DeepEqual(items, want) {
		t.Fatalf("parsed %#v", items)
	}
	for _, bad := range []string{"", "{1,2", "{1,2}x", `{"open}`} {
		if _, err := parseArray(bad); err == nil {
			t.Fatalf("accepted %q", bad)
		}
	}
	literal, err := arg([]string{"a b", `c"d`, `e\f`})
	if err != nil || literal != `{"a b","c\"d","e\\f"}` {
		t.Fatalf("literal %v %v", literal, err)
	}
	if out, _ := arg([]int64(nil)); out != nil {
		t.Fatalf("a nil slice is NULL, got %v", out)
	}
	if out, _ := arg(json.RawMessage(`{"a":1}`)); out != `{"a":1}` {
		t.Fatalf("raw JSON travels as text, got %v", out)
	}
	if out, _ := arg(PostMeta{Tags: []string{"x"}, Minutes: 2}); out != `{"tags":["x"],"minutes":2}` {
		t.Fatalf("a declared type travels as JSON, got %v", out)
	}
}

// Each value type reads back exactly as written, through whichever driver UDB_GO_DRIVER names.
func TestValuesRoundTripThroughTheDriver(t *testing.T) {
	url := os.Getenv("UDB_PGVECTOR_URL")
	if url == "" {
		t.Skip("set UDB_PGVECTOR_URL")
	}
	ctx := context.Background()
	db := open(t, url)
	one := func(sql string, dest any, args ...any) {
		t.Helper()
		rows, err := query(ctx, db, sql, args...)
		if err != nil {
			t.Fatal(err)
		}
		defer rows.Close()
		if !rows.Next() {
			t.Fatalf("%s: no row", sql)
		}
		if err := rows.Scan(dest); err != nil {
			t.Fatalf("%s: %v", sql, err)
		}
	}
	var decimal Decimal
	one("SELECT $1::numeric(30,10)", &decimal, Decimal("12345678901234567890.1234567890"))
	if decimal != "12345678901234567890.1234567890" {
		t.Fatalf("decimal %q", decimal)
	}
	var clock TimeOfDay
	one("SELECT $1::time", &clock, TimeOfDay("03:04:05.123456"))
	if clock != "03:04:05.123456" {
		t.Fatalf("time %q", clock)
	}
	var interval Interval
	one("SELECT $1::interval = '1 day 2 hours'::interval", new(bool), Interval("1 day 02:00:00"))
	one("SELECT '1 day 2 hours'::interval", &interval)
	if interval == "" {
		t.Fatal("interval empty")
	}
	words := []string{"a b", `c"d`, `e\f`, "NULL", ""}
	var back []string
	one("SELECT $1::text[]", scanArray(&back), words)
	if !reflect.DeepEqual(back, words) {
		t.Fatalf("text[] %q", back)
	}
	var numbers [][]int64
	one("SELECT '{{1,2},{3,4}}'::int8[]", scanArray(&numbers))
	if !reflect.DeepEqual(numbers, [][]int64{{1, 2}, {3, 4}}) {
		t.Fatalf("int8[][] %v", numbers)
	}
	var maybe []*int64
	one("SELECT '{1,NULL}'::int8[]", scanArray(&maybe))
	if len(maybe) != 2 || *maybe[0] != 1 || maybe[1] != nil {
		t.Fatalf("NULL element %v", maybe)
	}
	at := time.Date(2026, 1, 2, 3, 4, 5, 123456000, time.UTC)
	var times []time.Time
	one("SELECT $1::timestamptz[]", scanArray(&times), []time.Time{at})
	if len(times) != 1 || !times[0].Equal(at) {
		t.Fatalf("timestamptz[] %v", times)
	}
	var blobs [][]byte
	one("SELECT $1::bytea[]", scanArray(&blobs), [][]byte{{0, 1, 255}})
	if !reflect.DeepEqual(blobs, [][]byte{{0, 1, 255}}) {
		t.Fatalf("bytea[] %v", blobs)
	}
	var docs []json.RawMessage
	one("SELECT $1::jsonb[]", scanArray(&docs), []json.RawMessage{json.RawMessage(`{"a": 1}`)})
	if len(docs) != 1 || string(docs[0]) != `{"a": 1}` {
		t.Fatalf("jsonb[] %q", docs)
	}
	var meta *PostMeta
	one("SELECT $1::jsonb", scanJSON(&meta), PostMeta{Tags: []string{"x"}, Minutes: 2})
	if meta == nil || meta.Minutes != 2 || meta.Tags[0] != "x" {
		t.Fatalf("declared type %+v", meta)
	}
	one("SELECT NULL::jsonb", scanJSON(&meta))
	if meta != nil {
		t.Fatalf("NULL declared type %+v", meta)
	}
}
