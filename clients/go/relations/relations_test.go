package relations

// Needs UDB_PG_RELATIONS_URL naming a database that `udb push` gave relations.udb; the test
// empties its tables.

import (
	"context"
	"os"
	"reflect"
	"testing"
)

func ptr[T any](v T) *T { return &v }

func TestRelationsLoadInOneQueryEachAndFilterAcrossTables(t *testing.T) {
	url := os.Getenv("UDB_PG_RELATIONS_URL")
	if url == "" {
		t.Skip("set UDB_PG_RELATIONS_URL")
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
	for _, clear := range []func() (int64, error){
		func() (int64, error) { return db.Seat.Delete(ctx, All()) },
		func() (int64, error) { return db.Room.Delete(ctx, All()) },
		func() (int64, error) { return db.Person.Delete(ctx, All()) },
	} {
		_, err := clear()
		must(err)
	}
	// Ann manages Bob and Cy; Dee has no manager and no reports.
	for _, person := range []PersonCreate{{Id: 1, Name: "Ann"}, {Id: 2, Name: "Bob", ManagerId: ptr(int64(1))}, {Id: 3, Name: "Cy", ManagerId: ptr(int64(1))}, {Id: 4, Name: "Dee"}} {
		_, err := db.Person.Create(ctx, person)
		must(err)
	}
	// Two rooms share a number and differ by building: the key is the pair.
	for _, room := range []RoomCreate{{Building: "north", Number: 1, Name: "Lab"}, {Building: "south", Number: 1, Name: "Hall"}} {
		_, err := db.Room.Create(ctx, room)
		must(err)
	}
	for _, seat := range []SeatCreate{
		{Id: 10, Building: "north", Number: 1, PersonId: ptr(int64(2))},
		{Id: 11, Building: "north", Number: 1},
		{Id: 12, Building: "south", Number: 1, PersonId: ptr(int64(3))},
	} {
		_, err := db.Seat.Create(ctx, seat)
		must(err)
	}
	names := func(where Cond) (out []string) {
		t.Helper()
		people, err := db.Person.FindMany(ctx, Query{Where: where, OrderBy: []OrderBy{PersonCols.Id.Asc()}})
		must(err)
		for _, p := range people {
			out = append(out, p.Name)
		}
		return
	}

	// To-one over a nullable key, and its to-many other side, on the same table.
	people, err := db.Person.FindMany(ctx, Query{OrderBy: []OrderBy{PersonCols.Id.Asc()}})
	must(err)
	must(db.LoadPersonManager(ctx, people))
	must(db.LoadPersonReports(ctx, people))
	if people[0].Manager != nil || people[1].Manager.Name != "Ann" || people[2].Manager.Name != "Ann" || people[3].Manager != nil {
		t.Fatalf("managers %+v", people)
	}
	if len(people[0].Reports) != 2 || people[0].Reports[0].Name != "Bob" || people[0].Reports[1].Name != "Cy" {
		t.Fatalf("reports %+v", people[0].Reports)
	}
	// No related rows is an empty list, not nil, once loaded.
	if people[3].Reports == nil || len(people[3].Reports) != 0 {
		t.Fatalf("dee's reports %#v", people[3].Reports)
	}
	// Records sharing a manager get their own copy.
	people[1].Manager.Name = "changed"
	if people[2].Manager.Name != "Ann" {
		t.Fatal("loaded records share memory")
	}

	// Composite keys, both directions.
	seats, err := db.Seat.FindMany(ctx, Query{OrderBy: []OrderBy{SeatCols.Id.Asc()}})
	must(err)
	must(db.LoadSeatRoom(ctx, seats))
	must(db.LoadSeatPerson(ctx, seats))
	if seats[0].Room.Name != "Lab" || seats[1].Room.Name != "Lab" || seats[2].Room.Name != "Hall" {
		t.Fatalf("rooms %+v", seats)
	}
	if seats[0].Person.Name != "Bob" || seats[1].Person != nil {
		t.Fatalf("seat people %+v", seats)
	}
	rooms, err := db.Room.FindMany(ctx, Query{OrderBy: []OrderBy{RoomCols.Building.Asc()}})
	must(err)
	must(db.LoadRoomSeats(ctx, rooms))
	ids := func(seats []Seat) (out []int64) {
		for _, s := range seats {
			out = append(out, s.Id)
		}
		return
	}
	if !reflect.DeepEqual(ids(rooms[0].Seats), []int64{10, 11}) || !reflect.DeepEqual(ids(rooms[1].Seats), []int64{12}) {
		t.Fatalf("room seats %+v", rooms)
	}
	// Loading nothing asks nothing.
	must(db.LoadRoomSeats(ctx, nil))

	// Conditions across relations: some, none, to-one, and nested through two tables.
	for _, c := range []struct {
		what  string
		where Cond
		want  []string
	}{
		{"has a report", WherePersonReports(Cond{}), []string{"Ann"}},
		{"has a report named Cy", WherePersonReports(PersonCols.Name.Eq("Cy")), []string{"Ann"}},
		{"has a report named Dee", WherePersonReports(PersonCols.Name.Eq("Dee")), nil},
		{"has no report", Not(WherePersonReports(Cond{})), []string{"Bob", "Cy", "Dee"}},
		{"managed by Ann", WherePersonManager(PersonCols.Name.Eq("Ann")), []string{"Bob", "Cy"}},
		{"sits in the Lab", WherePersonSeats(WhereSeatRoom(RoomCols.Name.Eq("Lab"))), []string{"Bob"}},
		{"manages someone in the Hall", WherePersonReports(WherePersonSeats(WhereSeatRoom(RoomCols.Name.Eq("Hall")))), []string{"Ann"}},
		{"has no seat, and a manager", Not(WherePersonSeats(Cond{})).And(PersonCols.ManagerId.NotNull()), nil},
	} {
		if got := names(c.where); !reflect.DeepEqual(got, c.want) {
			t.Fatalf("%s: got %v", c.what, got)
		}
	}
	north, err := db.Seat.Count(ctx, WhereSeatRoom(RoomCols.Building.Eq("north")).And(SeatCols.PersonId.IsNull()))
	must(err)
	if north != 1 {
		t.Fatalf("empty north seats %d", north)
	}

	// Keys far above a million stay apart: each report gets its own manager, each manager
	// only its own report.
	for _, person := range []PersonCreate{
		{Id: 2000000, Name: "Eve"}, {Id: 3000000, Name: "Fay"},
		{Id: 2000001, Name: "Gus", ManagerId: ptr(int64(2000000))}, {Id: 3000001, Name: "Hal", ManagerId: ptr(int64(3000000))},
	} {
		_, err := db.Person.Create(ctx, person)
		must(err)
	}
	big, err := db.Person.FindMany(ctx, Query{Where: PersonCols.Id.Gte(2000000), OrderBy: []OrderBy{PersonCols.Id.Asc()}})
	must(err)
	must(db.LoadPersonManager(ctx, big))
	must(db.LoadPersonReports(ctx, big))
	if big[1].Manager.Name != "Eve" || big[3].Manager.Name != "Fay" {
		t.Fatalf("managers %s %s", big[1].Manager.Name, big[3].Manager.Name)
	}
	if len(big[0].Reports) != 1 || big[0].Reports[0].Name != "Gus" || len(big[2].Reports) != 1 || big[2].Reports[0].Name != "Hal" {
		t.Fatalf("reports %+v %+v", big[0].Reports, big[2].Reports)
	}
}

// A nested create fills key fields across a composite key (a room's building and number)
// and a nullable one (a manager), in both directions, and a self relation.
func TestNestedCreatesFillCompositeAndNullableKeys(t *testing.T) {
	url := os.Getenv("UDB_PG_RELATIONS_URL")
	if url == "" {
		t.Skip("set UDB_PG_RELATIONS_URL")
	}
	ctx := context.Background()
	db := New(open(t, url))
	must := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	for _, clear := range []func() (int64, error){
		func() (int64, error) { return db.Seat.Delete(ctx, All()) },
		func() (int64, error) { return db.Room.Delete(ctx, All()) },
		func() (int64, error) { return db.Person.Delete(ctx, All()) },
	} {
		_, err := clear()
		must(err)
	}
	// A room and its seats: each seat gets the room's building and number.
	_, err := db.Room.Create(ctx, RoomCreate{Building: "east", Number: 7, Name: "Lab", Seats: []SeatCreate{{Id: 1}, {Id: 2}}})
	must(err)
	// A manager created first, with a report of her own, and a seat connected by the room.
	bob, err := db.Person.Create(ctx, PersonCreate{Id: 2, Name: "Bob",
		Manager: &ToOne[PersonCreate]{Create: &PersonCreate{Id: 1, Name: "Ann", Reports: []PersonCreate{{Id: 3, Name: "Cy"}}}},
		Seats:   []SeatCreate{{Id: 3, Room: &ToOne[RoomCreate]{Connect: RoomCols.Building.Eq("east").And(RoomCols.Number.Eq(7))}}},
	})
	must(err)
	if bob.ManagerId == nil || *bob.ManagerId != 1 {
		t.Fatalf("bob's manager %v", bob.ManagerId)
	}
	people, err := db.Person.FindMany(ctx, Query{OrderBy: []OrderBy{PersonCols.Id.Asc()}})
	must(err)
	managers := map[int64]*int64{}
	for _, p := range people {
		managers[p.Id] = p.ManagerId
	}
	if len(people) != 3 || managers[1] != nil || *managers[2] != 1 || *managers[3] != 1 {
		t.Fatalf("people %+v", people)
	}
	seats, err := db.Seat.FindMany(ctx, Query{OrderBy: []OrderBy{SeatCols.Id.Asc()}})
	must(err)
	type at struct {
		building string
		number   int64
		person   *int64
	}
	var got []at
	for _, s := range seats {
		got = append(got, at{s.Building, s.Number, s.PersonId})
	}
	if want := []at{{"east", 7, nil}, {"east", 7, nil}, {"east", 7, ptr(int64(2))}}; !reflect.DeepEqual(got, want) {
		t.Fatalf("seats %+v", got)
	}
}
