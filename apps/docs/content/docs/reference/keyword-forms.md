# Keyword forms

Before routines were written as `fn` with attributes and function calls, they were written with four keywords and SQL-like statements. Those forms still parse and mean exactly the same; the language server marks them deprecated, and `udb format` keeps a routine's text as written. New schemas use the function forms in the [functions reference](/docs/reference/functions).

The `orderTotal`, `restock` and `auditStock` routines of the [functions reference](/docs/reference/functions) in keyword form:

```udb
function orderTotal(orderId: Int): Int {
  let total = sum(OrderItem.qty * OrderItem.unitPrice where OrderItem.orderId == orderId)
  if (total == null) {
    return 0
  }
  return total
}

procedure restock(productId: Int, amount: Int) {
  if (amount <= 0) {
    raise "restock amount must be positive"
  }
  update Product set { stock: stock + amount } where id == productId
}

trigger auditStock after update on Product when (old.stock != new.stock) {
  insert StockEvent { productId: new.id, delta: new.stock - old.stock }
}
```

| Function form | Keyword form |
| --- | --- |
| `fn f(…): T` | `function f(…): T` |
| `fn p(…)`, `@procedure fn p(…)` | `procedure p(…)` |
| `@trigger(after, [update], on: M, when: c) fn t(new: M?, old: M?)` | `trigger t after update on M when (c)`; `new` and `old` are built-in names |
| `@action fn a(…): R`, `@action(in: s)` | `action a(…): R`, `action a(…) in s` |
| `findOne(M, rows)` | `one(M where c)` |
| `each(findMany(M, rows), (r) => { … })` | `for (r in M where c) { … }` |
| `chunk(n, findMany(M, rows), (r) => { … })` | `for (r in M where c chunk n) { … }` |
| `insert(M, { … })` | `insert M { … }` |
| `update(M, rows, { … })` | `update M set { … } where c` |
| `delete(M, rows)` | `delete M where c` |
| `raise("m")` | `raise "m"` |
| `count(M, rows)`, `exists(M, rows)` | `count(M where c)`, `exists(M where c)` |
| `sum(M, rows, (r) => r.a * r.b)` | `sum(M.a * M.b where c)` |
| `afterCommit(() => set(M, { … }))` | `set M { … }` in an `action` |
| `return findMany(M, rows)` | `return all(M where c)` |

In a keyword-form `where`, and in the values of `update … set`, a bare name is a variable when one is declared and otherwise a field of the queried model; `Model.field` is always the field. A condition that uses no field of its model is refused, so `where id == id` cannot silently match every row:

```text
schema.udb:2:39: the condition uses no field of `A`; write `A.field` for a field that shares a variable's name
```

`batch` has no keyword form.

## Reserved words

These cannot name a routine, parameter or variable: `let`, `if`, `else`, `for`, `in`, `return`, `raise`, `insert`, `update`, `delete`, `set`, `where`, `new`, `old`, `null`, `true`, `false`, `one`, `auth`.
