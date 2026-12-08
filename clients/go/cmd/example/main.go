// The blog example in Go. Run from clients/go, after `udb push` of
// ../typescript/examples/postgres/blog.udb:
//
//	DATABASE_URL=postgres://... go run ./cmd/example
package main

import (
	"context"
	"errors"
	"fmt"
	"log"
	"os"

	"blog"

	"github.com/jackc/pgx/v5"
)

func ptr[T any](v T) *T { return &v }

func main() {
	ctx := context.Background()
	conn, err := pgx.Connect(ctx, os.Getenv("DATABASE_URL"))
	if err != nil {
		log.Fatal(err)
	}
	defer conn.Close(ctx)
	db := blog.New(conn)
	check := func(err error) {
		if err != nil {
			log.Fatal(err)
		}
	}

	// Start clean so the example can run twice.
	_, err = db.User.Delete(ctx, blog.All())
	check(err)

	// id, role and created_at are the database's defaults unless set.
	ann, err := db.User.Create(ctx, blog.UserCreate{Email: "ann@example.com", Name: "Ann", Role: ptr(blog.RoleADMIN)})
	check(err)
	bob, err := db.User.Create(ctx, blog.UserCreate{Email: "bob@example.com", Name: "Bob"})
	check(err)
	cy, err := db.User.Create(ctx, blog.UserCreate{Email: "cy@example.com", Name: "Cy"})
	check(err)
	fmt.Println("created", ann.Name, ann.Role, "and", bob.Name, bob.Role)

	// Everything written in one transaction.
	check(db.Tx(ctx, func(tx *blog.DB) error {
		posts := []blog.PostCreate{
			{Id: 1, AuthorId: ann.Id, Title: "Postgres as a graph store", Body: "Recursive queries walk edges.", Meta: blog.PostMeta{Tags: []string{"graph"}, Minutes: 4}, Embedding: blog.Vector{1, 0, 0}},
			{Id: 2, AuthorId: ann.Id, Title: "Typed JSON columns", Body: "The database checks the shape.", Meta: blog.PostMeta{Tags: []string{"json"}, Minutes: 9, Featured: ptr(true)}, Embedding: blog.Vector{0, 1, 0}},
			{Id: 3, AuthorId: bob.Id, Title: "Vector search basics", Body: "Nearest neighbors by cosine distance.", Meta: blog.PostMeta{Tags: []string{"vector"}, Minutes: 6}, Embedding: blog.Vector{0.9, 0.1, 0}},
		}
		for _, post := range posts {
			if _, err := tx.Post.Create(ctx, post); err != nil {
				return err
			}
		}
		for _, edge := range []blog.FollowsCreate{{FollowerId: ann.Id, FolloweeId: bob.Id}, {FollowerId: bob.Id, FolloweeId: cy.Id}} {
			if _, err := tx.Follows.Create(ctx, edge); err != nil {
				return err
			}
		}
		return nil
	}))

	// Typed conditions and ordering.
	cols := blog.PostCols
	mine, err := db.Post.FindMany(ctx, blog.Query{Where: cols.AuthorId.Eq(ann.Id).And(cols.Title.Contains("JSON")), OrderBy: []blog.Order{cols.Id.Asc()}})
	check(err)
	fmt.Println("ann's JSON posts", len(mine), mine[0].Title, mine[0].Meta.Tags)

	updated, err := db.Post.Update(ctx, cols.AuthorId.Eq(ann.Id), cols.Views.Set(10))
	check(err)
	fmt.Println("updated", len(updated))

	// Relations: a condition across the relation, then one query to load it for every record.
	authors, err := db.User.FindMany(ctx, blog.Query{Where: blog.WhereUserPosts(cols.Views.Gte(10)), OrderBy: []blog.Order{blog.UserCols.Name.Asc()}})
	check(err)
	check(db.LoadUserPosts(ctx, authors))
	for _, author := range authors {
		fmt.Println("author with 10+ views", author.Name, "posts:", len(author.Posts))
	}

	// The database refuses JSON without the declared shape.
	_, err = db.Post.Create(ctx, blog.PostCreate{Id: 9, AuthorId: ann.Id, Title: "bad", Body: "bad", Meta: blog.PostMeta{Tags: []string{}, Minutes: 0}})
	fmt.Println("minutes 0 refused:", err != nil)

	hits, err := db.Post.Search(ctx, "post_text", "graph or vector", 5)
	check(err)
	for _, hit := range hits {
		fmt.Println("search", hit.Record.Title)
	}

	reached, err := db.ReachFollows(ctx, ann.Id, 2)
	check(err)
	for _, user := range reached {
		fmt.Println("reach in 2 hops", user.Name)
	}

	near, err := db.Post.Nearest(ctx, cols.Embedding, blog.Vector{1, 0, 0}, blog.Cosine, 2, blog.Cond{})
	check(err)
	for _, hit := range near {
		fmt.Printf("nearest %s %.3f\n", hit.Record.Title, hit.Distance)
	}

	// A transaction rolls back as a whole.
	_ = db.Tx(ctx, func(tx *blog.DB) error {
		if _, err := tx.Post.Update(ctx, cols.Id.Eq(1), cols.Views.Set(999)); err != nil {
			return err
		}
		return errors.New("changed my mind")
	})
	post, err := db.Post.FindFirst(ctx, blog.Query{Where: cols.Id.Eq(1)})
	check(err)
	fmt.Println("views after rollback", post.Views)
}
