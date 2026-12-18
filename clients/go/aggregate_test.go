package blog

// Aggregates and groups, list and JSON conditions, and nested creates. The end-to-end test
// needs UDB_PGVECTOR_URL naming a database that `udb push` gave clients/go/blog.udb; it
// empties the tables it uses.

import (
	"context"
	"encoding/json"
	"os"
	"reflect"
	"slices"
	"strings"
	"testing"
)

// Each condition is the operator PostgreSQL's indexes serve, with every value an argument.
func TestListAndJSONConditionsUseIndexedOperatorsAndBindTheirValues(t *testing.T) {
	cases := []struct {
		cond Cond
		sql  string
		args []any
	}{
		{FeedCacheCols.PostIds.Has(1), `"post_ids" @> $1`, []any{[]int64{1}}},
		{FeedCacheCols.PostIds.HasSome([]int64{2, 3}), `"post_ids" && $1`, []any{[]int64{2, 3}}},
		{FeedCacheCols.PostIds.HasEvery(nil), `"post_ids" @> $1`, []any{[]int64{}}},
		{FeedCacheCols.PostIds.IsEmpty(), `"post_ids" = '{}'`, nil},
		{PostCols.Meta.Contains(json.RawMessage(`{"tags":["go"]}`)), `"meta" @> $1::jsonb`, []any{json.RawMessage(`{"tags":["go"]}`)}},
		{PostCols.Meta.Member.Minutes().Gte(2), `("meta"->>'minutes')::bigint >= $1`, []any{int64(2)}},
		{PostCols.Meta.Member.Featured().IsNull(), `("meta"->>'featured')::boolean IS NULL`, nil},
		{PostCols.Views.Sum().Gt(4).And(CountRows().Gte(2)), `(sum("views")::bigint > $1 AND count(*) >= $2)`, []any{int64(4), int64(2)}},
	}
	for _, c := range cases {
		if got := number(c.cond.sql, 0); got != c.sql {
			t.Errorf("got %s, want %s", got, c.sql)
		}
		if !reflect.DeepEqual(c.cond.args, c.args) {
			t.Errorf("%s: args %#v", c.sql, c.cond.args)
		}
	}
	// A member name is a quoted literal inside the statement, never an argument's text.
	if got := member[string](jsonPath(`"meta"`).object("it's"), "a'b", "").name; got != `("meta"->'it''s'->>'a''b')` {
		t.Fatalf("member %s", got)
	}
	// The empty list sent for HasEvery(nil) is an array, not NULL.
	if text, err := arg([]int64{}); err != nil || text != "{}" {
		t.Fatalf("empty list %v %v", text, err)
	}
	for agg, want := range map[string]string{
		PostCols.Views.Avg().name:     `avg("views")::float8`,
		PostCols.Views.Max().name:     `max("views")`,
		UserCols.CreatedAt.Min().name: `min("created_at")`,
	} {
		if agg != want {
			t.Errorf("aggregate %s, want %s", agg, want)
		}
	}
}

func TestAggregatesGroupsConditionsAndNestedCreatesOnPostgres(t *testing.T) {
	url := os.Getenv("UDB_PGVECTOR_URL")
	if url == "" {
		t.Skip("set UDB_PGVECTOR_URL")
	}
	ctx := context.Background()
	db := New(open(t, url))
	must := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	ids := func(posts []Post, err error) (out []int64) {
		t.Helper()
		must(err)
		for _, p := range posts {
			out = append(out, p.Id)
		}
		return
	}
	_, err := db.User.Delete(ctx, All())
	must(err)
	_, err = db.FeedCache.Delete(ctx, All())
	must(err)
	// The other tests read the cache table whole: leave it empty.
	t.Cleanup(func() { _, _ = db.FeedCache.Delete(ctx, All()) })
	meta := func(minutes int64, tags ...string) PostMeta { return PostMeta{Tags: append([]string{}, tags...), Minutes: minutes} }

	// A create with children writes them after the row, each pointing at it.
	ann, err := db.User.Create(ctx, UserCreate{Email: "ann@example.com", Name: "Ann", Posts: []PostCreate{
		{Id: 1, Title: "one", Body: "b", Views: ptr[int64](5), Meta: meta(4, "graph")},
		{Id: 2, Title: "two", Body: "b", Views: ptr[int64](10), Meta: PostMeta{Tags: []string{"json", "go"}, Minutes: 9, Featured: ptr(true)}},
	}})
	must(err)
	if got := ids(db.Post.FindMany(ctx, Query{Where: PostCols.AuthorId.Eq(ann.Id), OrderBy: []OrderBy{PostCols.Id.Asc()}})); !reflect.DeepEqual(got, []int64{1, 2}) {
		t.Fatalf("ann's posts %v", got)
	}
	bob, err := db.User.Create(ctx, UserCreate{Email: "bob@example.com", Name: "Bob"})
	must(err)
	// A to-one parent is connected by a condition that matches exactly one record ...
	three, err := db.Post.Create(ctx, PostCreate{Id: 3, Title: "three", Body: "b", Views: ptr[int64](7), Meta: meta(6),
		Author: &ToOne[UserCreate]{Connect: UserCols.Email.Eq("bob@example.com")}})
	must(err)
	if three.AuthorId != bob.Id {
		t.Fatalf("connected to %s, want %s", three.AuthorId, bob.Id)
	}
	// ... or created first, with its own children: Cy, Cy's post 5, then post 4.
	four, err := db.Post.Create(ctx, PostCreate{Id: 4, Title: "four", Body: "b", Views: ptr[int64](3), Meta: meta(2),
		Author: &ToOne[UserCreate]{Create: &UserCreate{Email: "cy@example.com", Name: "Cy", Posts: []PostCreate{
			{Id: 5, Title: "five", Body: "b", Views: ptr[int64](1), Meta: meta(1)},
		}}}})
	must(err)
	cy, err := db.User.FindFirst(ctx, Query{Where: UserCols.Email.Eq("cy@example.com")})
	must(err)
	if cy == nil || four.AuthorId != cy.Id {
		t.Fatalf("created parent %+v for %+v", cy, four)
	}
	if got := ids(db.Post.FindMany(ctx, Query{Where: PostCols.AuthorId.Eq(cy.Id), OrderBy: []OrderBy{PostCols.Id.Asc()}})); !reflect.DeepEqual(got, []int64{4, 5}) {
		t.Fatalf("cy's posts %v", got)
	}

	// A nested create is all or nothing: a child the database refuses (minutes 0 breaks the
	// declared type) leaves no user; a parent no record matches, or one ambiguous, no post.
	_, err = db.User.Create(ctx, UserCreate{Email: "dee@example.com", Name: "Dee", Posts: []PostCreate{
		{Id: 6, Title: "ok", Body: "b", Meta: meta(1)},
		{Id: 7, Title: "bad", Body: "b", Meta: meta(0)},
	}})
	if SQLState(err) != "23514" {
		t.Fatalf("bad child: %v", err)
	}
	for _, link := range []*ToOne[UserCreate]{
		{Connect: UserCols.Email.Eq("nobody@example.com")},
		{Connect: All()},
		{},
		{Connect: All(), Create: &UserCreate{Email: "x@example.com", Name: "X"}},
	} {
		if _, err := db.Post.Create(ctx, PostCreate{Id: 8, Title: "t", Body: "b", Meta: meta(1), Author: link}); err == nil {
			t.Fatalf("created with %+v", link)
		}
	}
	// Inside Tx the nested writes are part of it, and go when it rolls back.
	failed := db.Tx(ctx, func(tx *DB) error {
		if _, err := tx.User.Create(ctx, UserCreate{Email: "eve@example.com", Name: "Eve", Posts: []PostCreate{{Id: 9, Title: "t", Body: "b", Meta: meta(1)}}}); err != nil {
			return err
		}
		return context.Canceled
	})
	users, err := db.User.Count(ctx, All())
	must(err)
	posts, err := db.Post.Count(ctx, All())
	must(err)
	if failed != context.Canceled || users != 3 || posts != 5 {
		t.Fatalf("after refused writes: %v, %d users, %d posts", failed, users, posts)
	}

	// Aggregates over rows; a sum of an Int column is an int64. Over no rows only the count
	// is there.
	sum, avg, low, high := PostCols.Views.Sum(), PostCols.Views.Avg(), PostCols.Views.Min(), PostCols.Views.Max()
	totals, err := db.Post.Aggregate(ctx, All(), sum, avg, low, high)
	must(err)
	if totals.Count != 5 || *sum.Of(totals) != 26 || *avg.Of(totals) != 5.2 || *low.Of(totals) != 1 || *high.Of(totals) != 10 {
		t.Fatalf("totals %+v", totals)
	}
	none, err := db.Post.Aggregate(ctx, PostCols.Id.Eq(99), sum)
	must(err)
	if none.Count != 0 || sum.Of(none) != nil || avg.Of(totals) == nil || PostCols.Id.Sum().Of(totals) != nil {
		t.Fatalf("over no rows %+v", none)
	}
	first, last := UserCols.CreatedAt.Min(), UserCols.CreatedAt.Max()
	span, err := db.User.Aggregate(ctx, All(), first, last)
	must(err)
	if first.Of(span) == nil || last.Of(span) == nil || last.Of(span).Before(*first.Of(span)) {
		t.Fatalf("created between %v and %v", first.Of(span), last.Of(span))
	}

	// Groups: the key is read into the model, Having keeps groups by their aggregates, and
	// they come in the order asked for.
	groups, err := db.Post.GroupBy(ctx, GroupQuery{
		By:         []Column{PostCols.AuthorId},
		Aggregates: []Aggregate{sum},
		Having:     sum.Gt(4),
		OrderBy:    []OrderBy{sum.Desc()},
	})
	must(err)
	type row struct {
		author string
		count  int64
		sum    int64
	}
	var got []row
	for _, g := range groups {
		got = append(got, row{g.Key.AuthorId, g.Count, *sum.Of(g.Totals)})
	}
	if want := []row{{ann.Id, 2, 15}, {bob.Id, 1, 7}}; !reflect.DeepEqual(got, want) {
		t.Fatalf("groups %+v, want %+v", got, want)
	}
	groups, err = db.Post.GroupBy(ctx, GroupQuery{By: []Column{PostCols.AuthorId}, Where: PostCols.Views.Lt(10), Having: CountRows().Gte(2), Limit: 1})
	must(err)
	if len(groups) != 1 || groups[0].Key.AuthorId != cy.Id || groups[0].Count != 2 {
		t.Fatalf("by count %+v", groups)
	}
	if _, err := db.Post.GroupBy(ctx, GroupQuery{}); err == nil {
		t.Fatal("grouped by nothing")
	}
	if _, err := db.Post.GroupBy(ctx, GroupQuery{By: []Column{UserCols.Email}}); err == nil || !strings.Contains(err.Error(), "not a column of Post") {
		t.Fatalf("another model's column: %v", err)
	}

	// Conditions inside JSON: containment, and typed members.
	if got := ids(db.Post.FindMany(ctx, Query{Where: PostCols.Meta.Contains(json.RawMessage(`{"tags":["go"]}`))})); !reflect.DeepEqual(got, []int64{2}) {
		t.Fatalf("contains %v", got)
	}
	if got := ids(db.Post.FindMany(ctx, Query{Where: PostCols.Meta.Member.Minutes().Gte(6), OrderBy: []OrderBy{PostCols.Meta.Member.Minutes().Desc()}})); !reflect.DeepEqual(got, []int64{2, 3}) {
		t.Fatalf("minutes %v", got)
	}
	if got := ids(db.Post.FindMany(ctx, Query{Where: PostCols.Meta.Member.Featured().Eq(true)})); !reflect.DeepEqual(got, []int64{2}) {
		t.Fatalf("featured %v", got)
	}
	if n, err := db.Post.Count(ctx, PostCols.Meta.Member.Featured().IsNull()); err != nil || n != 4 {
		t.Fatalf("not featured %d %v", n, err)
	}

	// Conditions on a list column.
	for user, list := range map[string][]int64{ann.Id: {3, 1}, bob.Id: {2}, cy.Id: {}} {
		_, err := db.FeedCache.Create(ctx, FeedCacheCreate{UserId: user, PostIds: list})
		must(err)
	}
	owners := func(where Cond) (out []string) {
		t.Helper()
		found, err := db.FeedCache.FindMany(ctx, Query{Where: where})
		must(err)
		names := map[string]string{ann.Id: "ann", bob.Id: "bob", cy.Id: "cy"}
		for _, f := range found {
			out = append(out, names[f.UserId])
		}
		slices.Sort(out)
		return
	}
	sorted := func(names ...string) []string { return names }
	for _, c := range []struct {
		where Cond
		want  []string
	}{
		{FeedCacheCols.PostIds.Has(1), sorted("ann")},
		{FeedCacheCols.PostIds.HasSome([]int64{2, 3}), sorted("ann", "bob")},
		{FeedCacheCols.PostIds.HasSome(nil), nil},
		{FeedCacheCols.PostIds.HasEvery([]int64{1, 3}), sorted("ann")},
		{FeedCacheCols.PostIds.HasEvery(nil), sorted("ann", "bob", "cy")},
		{FeedCacheCols.PostIds.IsEmpty(), sorted("cy")},
		{Not(FeedCacheCols.PostIds.IsEmpty()), sorted("ann", "bob")},
	} {
		if got := owners(c.where); !reflect.DeepEqual(got, c.want) {
			t.Errorf("%s: got %v, want %v", number(c.where.sql, 0), got, c.want)
		}
	}
}
