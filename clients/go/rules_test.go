package blog

import (
	"context"
	"os"
	"strings"
	"testing"
	"time"
)

// With rules "client", no database role or policy exists: inside As the client applies the
// role's compiled rules to every statement, and refuses what it cannot check. The rules here
// are set by hand as `udb generate` writes them for such a schema. Needs UDB_PGVECTOR_URL, as
// TestGeneratedClientOnPostgres does.
func TestAsAppliesClientCheckedRules(t *testing.T) {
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
	refused := func(err error, want string) {
		t.Helper()
		if err == nil || !strings.Contains(err.Error(), want) {
			t.Fatalf("want an error with %q, got %v", want, err)
		}
	}

	suffix := time.Now().Format("150405.000000")
	ann, err := db.User.Create(ctx, UserCreate{Email: "ann-rules-" + suffix + "@example.com", Name: "Ann"})
	must(err)
	bob, err := db.User.Create(ctx, UserCreate{Email: "bob-rules-" + suffix + "@example.com", Name: "Bob"})
	must(err)
	defer func() { _, _ = db.User.Delete(ctx, UserCols.Id.In(ann.Id, bob.Id)) }()
	for _, p := range []PostCreate{
		{Id: 9101, AuthorId: ann.Id, Title: "mine", Body: "a", Meta: PostMeta{Tags: []string{}, Minutes: 1}},
		{Id: 9102, AuthorId: bob.Id, Title: "theirs", Body: "b", Meta: PostMeta{Tags: []string{}, Minutes: 1}},
	} {
		_, err := db.Post.Create(ctx, p)
		must(err)
	}

	saved := clientRules
	defer func() { clientRules = saved }()
	mine := `("posts"."author_id" = (SELECT NULLIF(pg_catalog.current_setting('udb.userid', TRUE), '')::uuid))`
	clientRules = map[string]tableRules{
		"Post": {name: `"public"."posts"`, base: `"posts"`, columns: db.Post.columns, roles: map[string]ruleSet{
			"reader": {read: mine, create: mine, update: mine, updateCheck: mine, denyUpdate: []string{`"views"`}},
			// May delete any post, but not see views: a delete filtering on views must not reveal them.
			"auditor": {read: "TRUE", delete: "TRUE", denyRead: []string{`"views"`}},
		}},
		"User": {name: `"public"."users"`, base: `"users"`, columns: db.User.columns, roles: map[string]ruleSet{
			"reader": {read: `("users"."id" = (SELECT NULLIF(pg_catalog.current_setting('udb.userid', TRUE), '')::uuid))`},
		}},
	}
	asRoleNamed := func(user, role string, fn func(*DB) error) error {
		return asRole(ctx, conn, nil, false, "client", false, []string{"reader", "auditor"}, func(*DB) (string, [][2]string, error) {
			return role, [][2]string{{"udb.userid", user}}, nil
		}, fn)
	}
	as := func(user string, fn func(*DB) error) error {
		return asRoleNamed(user, "reader", fn)
	}
	ours := PostCols.Id.In(9101, 9102)

	// Reads see only the role's rows, counting and relation filters included.
	must(as(ann.Id, func(tx *DB) error {
		posts, err := tx.Post.FindMany(ctx, Query{Where: ours})
		if err != nil || len(posts) != 1 || posts[0].Id != 9101 {
			t.Fatalf("reader sees %v, %v", posts, err)
		}
		n, err := tx.Post.Count(ctx, ours.And(WherePostAuthor(UserCols.Name.Eq("Bob"))))
		if err != nil || n != 0 {
			t.Fatalf("a hidden author matched: %d, %v", n, err)
		}
		return nil
	}))
	// A transaction opened inside As applies the same rules: it is never an unchecked client.
	must(as(ann.Id, func(tx *DB) error {
		return tx.Tx(ctx, func(inner *DB) error {
			posts, err := inner.Post.FindMany(ctx, Query{Where: ours})
			if err != nil || len(posts) != 1 || posts[0].Id != 9101 {
				t.Fatalf("a nested transaction sees %v, %v", posts, err)
			}
			return nil
		})
	}))
	// A new or changed row must pass the rule; a denied column or operation is refused.
	refused(as(ann.Id, func(tx *DB) error {
		_, err := tx.Post.Create(ctx, PostCreate{Id: 9103, AuthorId: bob.Id, Title: "x", Body: "x", Meta: PostMeta{Tags: []string{}, Minutes: 1}})
		return err
	}), "violates the rules of role")
	refused(as(ann.Id, func(tx *DB) error {
		_, err := tx.Post.Update(ctx, PostCols.Id.Eq(9101), PostCols.AuthorId.Set(bob.Id))
		return err
	}), "violates the rules of role")
	refused(as(ann.Id, func(tx *DB) error {
		_, err := tx.Post.Update(ctx, ours, PostCols.Views.Set(99))
		return err
	}), `may not set "views"`)
	// A refused write never stands, even when fn ignores the error and returns nil: the
	// database itself aborted the statement, so the transaction cannot commit it.
	_ = as(ann.Id, func(tx *DB) error {
		_, _ = tx.Post.Create(ctx, PostCreate{Id: 9104, AuthorId: bob.Id, Title: "x", Body: "x", Meta: PostMeta{Tags: []string{}, Minutes: 1}})
		_, _ = tx.Post.Update(ctx, PostCols.Id.Eq(9101), PostCols.AuthorId.Set(bob.Id))
		return nil
	})
	if n, err := db.Post.Count(ctx, PostCols.Id.Eq(9104).Or(PostCols.AuthorId.Eq(bob.Id).And(PostCols.Id.Eq(9101)))); err != nil || n != 0 {
		t.Fatalf("a refused write stood: %d, %v", n, err)
	}
	refused(as(ann.Id, func(tx *DB) error {
		_, err := tx.Post.Delete(ctx, ours)
		return err
	}), "may not delete Post")
	must(as(ann.Id, func(tx *DB) error {
		changed, err := tx.Post.Update(ctx, ours, PostCols.Title.Set("edited"))
		if err == nil && len(changed) != 1 {
			t.Fatalf("updated %d rows", len(changed))
		}
		return err
	}))
	// A delete filtering on a hidden column could tell its values by which rows go: refused,
	// and nothing is deleted.
	refused(asRoleNamed(ann.Id, "auditor", func(tx *DB) error {
		_, err := tx.Post.Delete(ctx, ours.And(PostCols.Views.Gt(-1)))
		return err
	}), "hides columns from it")
	if n, err := db.Post.Count(ctx, ours); err != nil || n != 2 {
		t.Fatalf("posts after a refused delete: %d, %v", n, err)
	}
	// Aggregates and groups count only the rows the role may read, and never a hidden column.
	must(as(ann.Id, func(tx *DB) error {
		totals, err := tx.Post.Aggregate(ctx, ours, PostCols.Id.Max())
		if err != nil || totals.Count != 1 || *PostCols.Id.Max().Of(totals) != 9101 {
			t.Fatalf("reader aggregates %+v, %v", totals, err)
		}
		groups, err := tx.Post.GroupBy(ctx, GroupQuery{By: []Column{PostCols.AuthorId}, Where: ours})
		if err != nil || len(groups) != 1 || groups[0].Key.AuthorId != ann.Id {
			t.Fatalf("reader groups %+v, %v", groups, err)
		}
		return nil
	}))
	refused(asRoleNamed(ann.Id, "auditor", func(tx *DB) error {
		_, err := tx.Post.Aggregate(ctx, ours, PostCols.Views.Sum())
		return err
	}), `"views" does not exist`)
	refused(as(ann.Id, func(tx *DB) error {
		_, err := tx.Post.GroupBy(ctx, GroupQuery{By: []Column{PostCols.AuthorId}, Where: ours, Having: Raw("count(*) > ?", 0)})
		return err
	}), "not checked by the client")
	// A nested create applies the same rules to every record it writes: connecting Bob makes
	// a post the reader may not create, and nothing is written.
	refused(as(ann.Id, func(tx *DB) error {
		_, err := tx.Post.Create(ctx, PostCreate{Id: 9105, Title: "x", Body: "x", Meta: PostMeta{Tags: []string{}, Minutes: 1},
			Author: &ToOne[UserCreate]{Connect: UserCols.Id.Eq(ann.Id)}})
		if err != nil {
			return err
		}
		_, err = tx.Post.Create(ctx, PostCreate{Id: 9106, Title: "x", Body: "x", Meta: PostMeta{Tags: []string{}, Minutes: 1},
			Author: &ToOne[UserCreate]{Connect: UserCols.Id.Eq(bob.Id)}})
		return err
	}), "connect: 0 User records match")
	if n, err := db.Post.Count(ctx, PostCols.Id.In(9105, 9106)); err != nil || n != 0 {
		t.Fatalf("nested creates inside a refused As stood: %d, %v", n, err)
	}
	// What the client cannot see into is refused.
	refused(as(ann.Id, func(tx *DB) error {
		_, err := tx.Post.FindMany(ctx, Query{Where: Raw(`"id" = ?`, 9102)})
		return err
	}), "not checked by the client")
	refused(as(ann.Id, func(tx *DB) error {
		_, err := tx.ReachUserFollowing(ctx, ann.Id, 1)
		return err
	}), "not checked by the client")

	// Outside As nothing is filtered, and only Ann's post changed.
	posts, err := db.Post.FindMany(ctx, Query{Where: ours, OrderBy: []OrderBy{PostCols.Id.Asc()}})
	must(err)
	if len(posts) != 2 || posts[0].Title != "edited" || posts[1].Title != "theirs" || posts[0].AuthorId != ann.Id {
		t.Fatalf("after: %+v", posts)
	}
}
