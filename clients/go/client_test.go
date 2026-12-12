package blog

// The end-to-end test needs UDB_PGVECTOR_URL naming a database that `udb push` gave
// clients/go/blog.udb; it empties the tables it uses.

import (
	"context"
	"errors"
	"os"
	"reflect"
	"strings"
	"testing"
)

func TestConditionsNumberTheirArgumentsAndKeepValuesOutOfTheText(t *testing.T) {
	c := PostCols.Views.Gte(5).And(PostCols.Title.Contains("50%_off").Or(Not(PostCols.Id.In(1, 2))))
	want := `("views" >= $1 AND ("title" LIKE $2 OR NOT ("id" IN ($3, $4))))`
	if got := number(c.sql, 0); got != want {
		t.Fatalf("got %s", got)
	}
	if !reflect.DeepEqual(c.args, []any{int64(5), `%50\%\_off%`, int64(1), int64(2)}) {
		t.Fatalf("args %v", c.args)
	}
	if got := number(Raw(`"meta" ?? 'tags' AND "views" > ?`, 3).sql, 2); got != `"meta" ? 'tags' AND "views" > $3` {
		t.Fatalf("raw %s", got)
	}
	if (Cond{}).And(All()).sql != "TRUE" || PostCols.Id.In().sql != "FALSE" {
		t.Fatal("empty conditions")
	}
}

func TestVectorsRoundTripThroughPgvectorText(t *testing.T) {
	text, _ := Vector{1, 2.5, -3}.Value()
	if text != "[1,2.5,-3]" {
		t.Fatalf("got %v", text)
	}
	var back Vector
	if err := back.Scan("[1,2.5,-3]"); err != nil || !reflect.DeepEqual(back, Vector{1, 2.5, -3}) {
		t.Fatalf("%v %v", back, err)
	}
	if null, _ := Vector(nil).Value(); null != nil || back.Scan(nil) != nil || back != nil {
		t.Fatal("NULL")
	}
	if back.Scan("1,2") == nil || back.Scan("[a]") == nil {
		t.Fatal("malformed text accepted")
	}
}

func ptr[T any](v T) *T { return &v }

func TestGeneratedClientOnPostgres(t *testing.T) {
	url := os.Getenv("UDB_PGVECTOR_URL")
	if url == "" {
		t.Skip("set UDB_PGVECTOR_URL")
	}
	ctx := context.Background()
	conn := open(t, url)
	db := New(conn)
	must := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	titles := func(posts []Post) (out []string) {
		for _, p := range posts {
			out = append(out, p.Title)
		}
		return
	}

	// Update and Delete refuse the zero condition.
	if _, err := db.User.Delete(ctx, Cond{}); err == nil {
		t.Fatal("deleted without a condition")
	}
	if _, err := db.Post.Update(ctx, Cond{}, PostCols.Views.Set(1)); err == nil {
		t.Fatal("updated without a condition")
	}
	_, err := db.User.Delete(ctx, All())
	must(err)

	// Defaults come from the database: id, role, created_at.
	ann, err := db.User.Create(ctx, UserCreate{Email: "ann@example.com", Name: "Ann", Role: ptr(RoleADMIN)})
	must(err)
	bob, err := db.User.Create(ctx, UserCreate{Email: "bob@example.com", Name: "Bob"})
	must(err)
	cy, err := db.User.Create(ctx, UserCreate{Email: "cy@example.com", Name: "Cy"})
	must(err)
	if len(ann.Id) != 36 || ann.Role != RoleADMIN || bob.Role != RoleMEMBER || ann.CreatedAt.IsZero() {
		t.Fatalf("defaults: %+v %+v", ann, bob)
	}

	posts := []PostCreate{
		{Id: 1, AuthorId: ann.Id, Title: "Postgres as a graph store", Body: "Recursive queries walk edges.", Meta: PostMeta{Tags: []string{"graph"}, Minutes: 4}, Embedding: Vector{1, 0, 0}},
		{Id: 2, AuthorId: ann.Id, Title: "Typed JSON columns", Body: "The database checks the shape.", Meta: PostMeta{Tags: []string{"json"}, Minutes: 9, Featured: ptr(true)}, Embedding: Vector{0, 1, 0}},
		{Id: 3, AuthorId: bob.Id, Title: "Vector search basics", Body: "Nearest neighbors by cosine distance.", Meta: PostMeta{Tags: []string{"vector"}, Minutes: 6}, Embedding: Vector{0.9, 0.1, 0}},
		{Id: 4, AuthorId: bob.Id, Title: "No embedding", Body: "Plain.", Meta: PostMeta{Tags: []string{}, Minutes: 1}},
	}
	for _, post := range posts {
		stored, err := db.Post.Create(ctx, post)
		must(err)
		if stored.Views != 0 || !reflect.DeepEqual(stored.Meta, post.Meta) || !reflect.DeepEqual(stored.Embedding, post.Embedding) {
			t.Fatalf("stored %+v", stored)
		}
	}

	// As a reader, Bob sees his own posts only and may not change them; nothing outlives
	// the transaction, so the client sees every post again afterwards.
	var seen []string
	err = db.As(ctx, Auth{Role: RoleReader, UserId: bob.Id}, func(tx *DB) error {
		mine, err := tx.Post.FindMany(ctx, Query{OrderBy: []OrderBy{PostCols.Id.Asc()}})
		if err != nil {
			return err
		}
		seen = titles(mine)
		_, err = tx.Post.Update(ctx, All(), PostCols.Views.Set(1))
		return err
	})
	if SQLState(err) != "42501" || !reflect.DeepEqual(seen, []string{"Vector search basics", "No embedding"}) {
		t.Fatalf("as reader: %v %v", seen, err)
	}
	if every, err := db.Post.Count(ctx, All()); err != nil || every != 4 {
		t.Fatalf("after as: %d %v", every, err)
	}
	// The same in a transaction that only reads: the rows are the reader's, and a write is
	// refused for the transaction it is in.
	seen = nil
	err = db.AsRead(ctx, Auth{Role: RoleReader, UserId: bob.Id}, func(tx *DB) error {
		mine, err := tx.Post.FindMany(ctx, Query{OrderBy: []OrderBy{PostCols.Id.Asc()}})
		if err != nil {
			return err
		}
		seen = titles(mine)
		_, err = tx.Post.Update(ctx, All(), PostCols.Views.Set(1))
		return err
	})
	if SQLState(err) != "25006" || !reflect.DeepEqual(seen, []string{"Vector search basics", "No embedding"}) {
		t.Fatalf("as reader, reading only: %v %v", seen, err)
	}
	err = db.Read(ctx, func(tx *DB) error {
		_, err := tx.Post.Update(ctx, All(), PostCols.Views.Set(1))
		return err
	})
	if SQLState(err) != "25006" {
		t.Fatalf("a write in Read: %v", err)
	}
	if err := db.As(ctx, Auth{Role: "postgres"}, func(*DB) error { return nil }); err == nil || !strings.Contains(err.Error(), "not a role of the schema") {
		t.Fatalf("undeclared role: %v", err)
	}
	must(db.Tx(ctx, func(tx *DB) error {
		if err := tx.As(ctx, Auth{Role: RoleReader, UserId: bob.Id}, func(*DB) error { return nil }); err == nil {
			t.Fatal("as inside a transaction")
		}
		return nil
	}))

	// Conditions, ordering, paging, count.
	found, err := db.Post.FindMany(ctx, Query{Where: PostCols.AuthorId.Eq(ann.Id).Or(PostCols.Title.ContainsFold("VECTOR")), OrderBy: []OrderBy{PostCols.Id.Desc()}, Limit: 2, Offset: 1})
	must(err)
	if !reflect.DeepEqual(titles(found), []string{"Typed JSON columns", "Postgres as a graph store"}) {
		t.Fatalf("found %v", titles(found))
	}
	count, err := db.Post.Count(ctx, PostCols.Embedding.IsNull())
	must(err)
	first, err := db.Post.FindFirst(ctx, Query{Where: PostCols.Id.Eq(99)})
	must(err)
	if count != 1 || first != nil {
		t.Fatalf("count %d first %v", count, first)
	}

	// Update returns the rows as stored; the database refuses JSON without the declared shape.
	updated, err := db.Post.Update(ctx, PostCols.AuthorId.Eq(ann.Id), PostCols.Views.Set(10))
	must(err)
	if len(updated) != 2 || updated[0].Views != 10 {
		t.Fatalf("updated %+v", updated)
	}
	_, err = db.Post.Create(ctx, PostCreate{Id: 9, AuthorId: ann.Id, Title: "bad", Body: "bad", Meta: PostMeta{Tags: []string{}, Minutes: 0}})
	if SQLState(err) != "23514" {
		t.Fatalf("minutes 0: %v", err)
	}

	// Full-text search, graph traversal, nearest neighbors.
	hits, err := db.Post.Search(ctx, "post_text", "graph or vector", 5)
	must(err)
	if len(hits) != 2 || hits[0].Record.Id != 1 || hits[1].Record.Id != 3 || hits[0].Score <= 0 {
		t.Fatalf("hits %+v", hits)
	}
	for _, edge := range []FollowsCreate{{FollowerId: ann.Id, FolloweeId: bob.Id}, {FollowerId: bob.Id, FolloweeId: cy.Id}} {
		_, err := db.Follows.Create(ctx, edge)
		must(err)
	}
	names := func(users []User, err error) (out []string) {
		must(err)
		for _, u := range users {
			out = append(out, u.Name)
		}
		return
	}
	if got := names(db.ReachUserFollowing(ctx, ann.Id, 2)); !reflect.DeepEqual(got, []string{"Bob", "Cy"}) {
		t.Fatalf("reach %v", got)
	}
	if got := names(db.ReachUserFollowing(ctx, ann.Id, 1)); !reflect.DeepEqual(got, []string{"Bob"}) {
		t.Fatalf("one hop %v", got)
	}
	if got := names(db.ReachUserFollowers(ctx, cy.Id, 2)); !reflect.DeepEqual(got, []string{"Bob", "Ann"}) {
		t.Fatalf("inbound %v", got)
	}
	near, err := db.Post.Nearest(ctx, PostCols.Embedding, Vector{1, 0, 0}, Cosine, 10, Cond{})
	must(err)
	if len(near) != 3 || near[0].Record.Id != 1 || near[1].Record.Id != 3 || near[0].Distance != 0 || near[1].Distance >= near[2].Distance {
		t.Fatalf("near %+v", near)
	}
	near, err = db.Post.Nearest(ctx, PostCols.Embedding, Vector{1, 0, 0}, L2, 10, PostCols.AuthorId.Eq(bob.Id))
	must(err)
	if len(near) != 1 || near[0].Record.Id != 3 {
		t.Fatalf("filtered %+v", near)
	}

	// Relations: one query fills a relation on every record, and conditions reach across it.
	users, err := db.User.FindMany(ctx, Query{OrderBy: []OrderBy{UserCols.Name.Asc()}})
	must(err)
	must(db.LoadUserPosts(ctx, users))
	if !reflect.DeepEqual(titles(users[0].Posts), []string{"Postgres as a graph store", "Typed JSON columns"}) || len(users[2].Posts) != 0 {
		t.Fatalf("posts %+v", users)
	}
	withAuthor, err := db.Post.FindMany(ctx, Query{Where: WherePostAuthor(UserCols.Name.Eq("Bob")), OrderBy: []OrderBy{PostCols.Id.Asc()}})
	must(err)
	must(db.LoadPostAuthor(ctx, withAuthor))
	if len(withAuthor) != 2 || withAuthor[0].Author.Email != "bob@example.com" {
		t.Fatalf("bob's posts %+v", withAuthor)
	}
	silent, err := db.User.Count(ctx, Not(WhereUserPosts(Cond{})))
	must(err)
	popular, err := db.User.Count(ctx, WhereUserPosts(PostCols.Views.Gte(10)))
	must(err)
	if silent != 1 || popular != 1 {
		t.Fatalf("silent %d popular %d", silent, popular)
	}

	// A failed transaction leaves nothing; a committed one keeps its rows.
	failed := db.Tx(ctx, func(tx *DB) error {
		if _, err := tx.Post.Update(ctx, PostCols.Id.Eq(1), PostCols.Views.Set(999)); err != nil {
			return err
		}
		return errors.New("changed my mind")
	})
	post, err := db.Post.FindFirst(ctx, Query{Where: PostCols.Id.Eq(1)})
	must(err)
	if failed == nil || post.Views != 10 {
		t.Fatalf("rollback: %v %d", failed, post.Views)
	}
	must(db.Tx(ctx, func(tx *DB) error {
		_, err := tx.FeedCache.Create(ctx, FeedCacheCreate{UserId: ann.Id, PostIds: []int64{3, 1}})
		return err
	}))
	cache, err := db.FeedCache.FindFirst(ctx, Query{})
	must(err)
	if !reflect.DeepEqual(cache.PostIds, []int64{3, 1}) {
		t.Fatalf("cache %+v", cache)
	}

	// The cascade removes what pointed at a deleted user.
	deleted, err := db.User.Delete(ctx, UserCols.Email.Eq("bob@example.com"))
	must(err)
	left, err := db.Post.Count(ctx, Cond{})
	must(err)
	if deleted != 1 || left != 2 {
		t.Fatalf("deleted %d left %d", deleted, left)
	}
}

func TestRelationKeysNeverRunTogether(t *testing.T) {
	distinct := [][]any{
		// Integers beyond the Unicode range, which a quoted form prints alike.
		{int64(1114112)}, {int64(1114113)}, {int64(5000000)}, {int64(-1)}, {int64(0xD800)}, {int64(0xDFFF)},
		// The same digits as text, and parts that only differ in where they split.
		{"1114112"}, {"a", "bc"}, {"ab", "c"}, {"abc"}, {"a;string:1:b"}, {"a", "b"},
		{"north", int64(1)}, {"north", int64(11)}, {"north1", int64(1)},
	}
	seen := map[string]int{}
	for i, key := range distinct {
		if other, dup := seen[keyText(key)]; dup {
			t.Fatalf("%v and %v share the key %q", distinct[other], key, keyText(key))
		}
		seen[keyText(key)] = i
	}
	if keyText([]any{int64(7), "x"}) != keyText([]any{int64(7), "x"}) {
		t.Fatal("equal keys differ")
	}
}

// InTenant sets the tenant for one transaction only, and refuses a tenant without a schema
// instead of letting PostgreSQL skip it and read shared tables.
func TestInTenantIsTransactionScopedAndNeedsTheSchema(t *testing.T) {
	url := os.Getenv("UDB_PGVECTOR_URL")
	if url == "" {
		t.Skip("set UDB_PGVECTOR_URL")
	}
	ctx := context.Background()
	conn := open(t, url)
	path := func(q Querier) (out string) {
		rows, err := q.QueryContext(ctx, "SELECT current_setting('search_path')")
		if err != nil {
			t.Fatal(err)
		}
		defer rows.Close()
		for rows.Next() {
			if err := rows.Scan(&out); err != nil {
				t.Fatal(err)
			}
		}
		return
	}
	before := path(conn)
	if err := InTenant(ctx, conn, "nosuch", func(*DB) error { return nil }); err == nil || !strings.Contains(err.Error(), "has no schema") {
		t.Fatalf("missing tenant: %v", err)
	}
	if err := InTenant(ctx, conn, "Bad-Name", func(*DB) error { return nil }); err == nil {
		t.Fatal("bad tenant name accepted")
	}
	if _, err := conn.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS t_gotest`); err != nil {
		t.Fatal(err)
	}
	defer conn.ExecContext(ctx, `DROP SCHEMA t_gotest`)
	inside := ""
	if err := InTenant(ctx, conn, "gotest", func(db *DB) error { inside = path(db.q); return nil }); err != nil {
		t.Fatal(err)
	}
	if inside != `t_gotest, public` && inside != `"t_gotest", public` {
		t.Fatalf("inside: %q", inside)
	}
	if after := path(conn); after != before {
		t.Fatalf("search path leaked past the transaction: %q, was %q", after, before)
	}
}
