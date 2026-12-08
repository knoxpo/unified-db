package relations

import (
	"database/sql"
	"os"
	"strings"
	"testing"

	_ "github.com/jackc/pgx/v5/stdlib"
	_ "github.com/lib/pq"
)

// open connects through database/sql with the driver UDB_GO_DRIVER names: "pgx"
// (github.com/jackc/pgx/v5/stdlib, the default) or "postgres" (github.com/lib/pq). The
// generated package imports neither; the program that uses it picks one. One connection, so
// a test sees the session it changed.
func open(t *testing.T, url string) *sql.DB {
	t.Helper()
	driver := os.Getenv("UDB_GO_DRIVER")
	if driver == "" {
		driver = "pgx"
	}
	if driver == "postgres" && !strings.Contains(url, "sslmode=") {
		url += map[bool]string{true: "&", false: "?"}[strings.Contains(url, "?")] + "sslmode=disable"
	}
	db, err := sql.Open(driver, url)
	if err != nil {
		t.Fatal(err)
	}
	db.SetMaxOpenConns(1)
	t.Cleanup(func() { db.Close() })
	return db
}
