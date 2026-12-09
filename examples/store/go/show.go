// Output helpers shared by every step. typescript/steps/show.ts has the same ones.
package main

import (
	"errors"
	"fmt"
	"log"
	"strings"

	"github.com/jackc/pgx/v5/pgconn"
)

// show prints one line of output: `label: a, b, c`.
func show(label string, values ...any) {
	parts := make([]string, len(values))
	for i, v := range values {
		parts[i] = fmt.Sprint(v)
	}
	fmt.Printf("%s: %s\n", label, strings.Join(parts, ", "))
}

// refused is "accepted", or PostgreSQL's own message as the TypeScript client reports it.
func refused(err error) string {
	var pg *pgconn.PgError
	switch {
	case err == nil:
		return "accepted"
	case errors.As(err, &pg):
		return pg.Message
	default:
		return err.Error()
	}
}

// check stops the program on an error no step expects.
func check(err error) {
	if err != nil {
		log.Fatal(err)
	}
}

// must returns v, stopping the program on an error no step expects.
func must[T any](v T, err error) T {
	check(err)
	return v
}

// each turns items into show's values.
func each[T any](items []T, text func(T) any) []any {
	out := make([]any, len(items))
	for i, item := range items {
		out[i] = text(item)
	}
	return out
}

func ptr[T any](v T) *T { return &v }
