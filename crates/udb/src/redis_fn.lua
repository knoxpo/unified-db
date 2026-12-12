-- The function library of one redis datasource. `udb push` fills in the models (M) and the
-- compiled routines and loads it; clients only FCALL. Every function runs alone on the
-- server, so a row, its unique values and its index entries change together.
--
-- A field is stored as its tagged value in JSON text ({"Int":7}, {"Text":"a"}, "Null").
-- Integers are never turned into Lua numbers on the way to a key or an index: a double
-- would round them past 2^53.
local NULL = '"Null"'
local META = 'udb:meta'

local function fail(code, message)
  error({ err = 'UDB:' .. code .. ' ' .. message })
end

-- The tag and body of a stored value; nothing for null.
local function tag(text)
  if text == nil or text == NULL then return nil end
  local t, body = string.match(text, '^{"(%a+)":(.*)}$')
  if not t then fail('Invalid', 'a value is not in the row format') end
  return t, body
end

local function digits(body)
  if body == '-0' then return '0' end
  if body ~= '0' and not string.match(body, '^-?[1-9]%d*$') then
    fail('Invalid', 'expected an integer')
  end
  return body
end

local function uuid(text)
  local bytes = cjson.decode(text).Uuid
  if type(bytes) ~= 'table' or #bytes ~= 16 then fail('Invalid', 'expected a UUID') end
  local hex = {}
  for i = 1, 16 do hex[i] = string.format('%02x', bytes[i]) end
  hex = table.concat(hex)
  return hex:sub(1, 8) .. '-' .. hex:sub(9, 12) .. '-' .. hex:sub(13, 16) .. '-' .. hex:sub(17, 20) .. '-' .. hex:sub(21)
end

-- A value as it is written in a key: the text, the digits, the UUID.
local function plain(text)
  local t, body = tag(text)
  if t == nil then return nil end
  if t == 'Text' then return cjson.decode(text).Text end
  if t == 'Uuid' then return uuid(text) end
  if t == 'Bool' then return body end
  return digits(body)
end

-- An integer so that bytes order as the numbers do: sign, digit count, digits; a negative
-- one with every digit turned over.
local function encint(d)
  if d:sub(1, 1) == '-' then
    local n = d:sub(2)
    local turned = n:gsub('%d', function(c) return tostring(9 - tonumber(c)) end)
    return '0' .. string.format('%02d', 99 - #n) .. turned
  end
  return '1' .. string.format('%02d', #d) .. d
end

-- A value as one part of an index member. No part is the start of another, and parts order
-- as their values do, null first.
local function enc(text)
  local t, body = tag(text)
  if t == nil then return '0' end
  if t == 'Text' then
    local s = cjson.decode(text).Text:gsub('[%z\1]', function(c) return c == '\1' and '\1\2' or '\1\1' end)
    return '1' .. s .. '\0'
  end
  if t == 'Uuid' then return '1' .. (uuid(text):gsub('%-', '')) end
  if t == 'Bool' then return body == 'true' and '11' or '10' end
  return '1' .. encint(digits(body))
end

-- Byte order, whatever the server's locale makes of `<`.
local function less(x, y)
  for i = 1, math.min(#x, #y) do
    local a, b = x:byte(i), y:byte(i)
    if a ~= b then return a < b end
  end
  return #x < #y
end

local function named(md, name)
  return md.name .. '.' .. name
end

-- Refuses a value the field cannot hold.
local function check(md, name, text)
  local f = md.f[name]
  if not f then fail('Invalid', md.name .. ' has no field ' .. tostring(name)) end
  local t = tag(text)
  if t == nil then return end
  local want = f.a and 'Array' or f.t
  if t ~= want then fail('Invalid', named(md, name) .. ': expected ' .. want .. ', got ' .. t) end
  if f.e then
    local function walk(v)
      if type(v) ~= 'table' then return end
      if v.Array then
        for _, item in ipairs(v.Array) do walk(item) end
      elseif not f.e[v.Text] then
        fail('Invalid', named(md, name) .. ': ' .. tostring(v.Text) .. ' is not one of its values')
      end
    end
    walk(cjson.decode(text))
  end
end

local function required(md, row)
  for _, name in ipairs(md.order) do
    if row[name] == nil and not md.f[name].n then fail('Invalid', named(md, name) .. ' is required') end
  end
end

-- The part of a row's key after `prefix:`. Parts of a key of several fields escape % and :.
local function keyof(md, row)
  local parts = {}
  for i, name in ipairs(md.key) do
    local p = plain(row[name])
    if p == nil then fail('Invalid', named(md, name) .. ': a key is not null') end
    if #md.key > 1 then p = p:gsub('%%', '%%25'):gsub(':', '%%3A') end
    parts[i] = p
  end
  return table.concat(parts, ':')
end

local function load(md, k)
  local flat = redis.call('HGETALL', md.p .. ':' .. k)
  if #flat == 0 then return nil end
  local row = {}
  for i = 1, #flat, 2 do
    if flat[i + 1] ~= NULL then row[flat[i]] = flat[i + 1] end
  end
  return row
end

-- The index parts of `fields`, and whether one of them is null.
local function comps(fields, row)
  local out, null = {}, false
  for i, name in ipairs(fields) do
    out[i] = enc(row[name])
    null = null or row[name] == nil
  end
  return table.concat(out), null
end

local function member(x, k, row)
  return comps(x.f, row) .. k .. string.format('%05d', #k)
end

local function unindex(md, k, row)
  for _, u in ipairs(md.u) do
    local c, null = comps(u.f, row)
    if not null and redis.call('HGET', u.at, c) == k then redis.call('HDEL', u.at, c) end
  end
  for _, x in ipairs(md.x) do redis.call('ZREM', x.at, member(x, k, row)) end
end

local function index(md, k, row)
  for _, u in ipairs(md.u) do
    local c, null = comps(u.f, row)
    if not null then redis.call('HSET', u.at, c, k) end
  end
  for _, x in ipairs(md.x) do redis.call('ZADD', x.at, 0, member(x, k, row)) end
end

-- Refuses a unique value another row holds. An entry whose row is gone (it expired) or has
-- moved on is free, and is removed.
local function taken(md, k, row)
  for _, u in ipairs(md.u) do
    local c, null = comps(u.f, row)
    local other = not null and redis.call('HGET', u.at, c)
    if other and other ~= k then
      local held = load(md, other)
      if held and comps(u.f, held) == c then
        fail('Conflict', md.name .. ': ' .. table.concat(u.f, ', ') .. ' is taken')
      end
      redis.call('HDEL', u.at, c)
    end
  end
end

-- Every row a relation points at exists.
local function parents(md, row)
  for _, r in ipairs(md.refs) do
    local parent, at, null = M[r.m], {}, false
    for i, name in ipairs(r.f) do
      at[parent.key[i]] = row[name]
      null = null or row[name] == nil
    end
    if not null and redis.call('EXISTS', parent.p .. ':' .. keyof(parent, at)) == 0 then
      fail('Constraint', md.name .. ': no ' .. r.m .. ' has this ' .. table.concat(r.f, ', '))
    end
  end
end

-- Writes the whole row over `old`, with its unique values and index entries, and starts
-- its time to live anew. Everything that can refuse it has been checked by the caller.
local function write(md, k, row, old)
  local at = md.p .. ':' .. k
  if old then unindex(md, k, old) end
  local flat = {}
  for _, name in ipairs(md.order) do
    flat[#flat + 1] = name
    flat[#flat + 1] = row[name] or NULL
  end
  if row['@v'] then
    flat[#flat + 1] = '@v'
    flat[#flat + 1] = row['@v']
  end
  redis.call('DEL', at)
  redis.call('HSET', at, unpack(flat))
  if md.ttl then redis.call('EXPIRE', at, md.ttl) end
  index(md, k, row)
end

-- Sixteen random bytes from the client make every uuid() of one call: Lua has no secure
-- randomness of its own.
local seed, drawn = nil, 0
local function newuuid()
  if type(seed) ~= 'string' or not seed:match('^%x+$') or #seed ~= 32 then
    fail('Invalid', 'a uuid() default needs 16 random bytes from the client')
  end
  drawn = drawn + 1
  local hex = redis.sha1hex(seed .. ':' .. drawn):sub(1, 32)
  hex = hex:sub(1, 12) .. '4' .. hex:sub(14, 16) .. ('89ab'):sub(1 + tonumber(hex:sub(17, 17), 16) % 4, 1 + tonumber(hex:sub(17, 17), 16) % 4) .. hex:sub(18)
  local bytes = {}
  for i = 1, 16 do bytes[i] = tostring(tonumber(hex:sub(i * 2 - 1, i * 2), 16)) end
  return '{"Uuid":[' .. table.concat(bytes, ',') .. ']}'
end

local function now()
  local t = redis.call('TIME')
  return t[1] .. string.format('%06d', tonumber(t[2]))
end

local function fill(md, row)
  for _, name in ipairs(md.order) do
    local d = md.f[name].d
    if row[name] == nil and d then
      if d == 'now' then
        row[name] = '{"Timestamp":' .. now() .. '}'
      elseif d == 'uuid' then
        row[name] = newuuid()
      else
        row[name] = d
      end
    end
  end
end

-- A cursor travels as hex: an index entry holds bytes a client's text would not keep.
local function tohex(s)
  return (s:gsub('.', function(c) return string.format('%02x', c:byte()) end))
end
local function unhex(md, h)
  if #h % 2 ~= 0 or h:find('%X') then fail('Invalid', md.name .. ': the cursor is not one of this query') end
  return (h:gsub('%x%x', function(b) return string.char(tonumber(b, 16)) end))
end
local EXACT = 9007199254740992

local OPERATORS = { ['=='] = true, ['!='] = true, ['<'] = true, ['<='] = true, ['>'] = true, ['>='] = true }

local function holds(row, c)
  local a, op, b = row[c[1]], c[2], c[3]
  if b == NULL then b = nil end
  if a == nil or b == nil then
    if op == '==' then return a == b end
    if op == '!=' then return a ~= b end
    return false
  end
  local x, y = enc(a), enc(b)
  if op == '==' then return x == y end
  if op == '!=' then return x ~= y end
  if op == '<' then return less(x, y) end
  if op == '<=' then return not less(y, x) end
  if op == '>' then return less(y, x) end
  return not less(x, y)
end

-- The rows that pass every condition, as {key, row} pairs, found by the key, a unique
-- value or an index, in that order of preference. A model is never walked row by row: a
-- query none of them answers is refused. Every condition is checked again on the row
-- itself, so an index entry left behind by a row that expired gives nothing, and is removed.
-- opt: take (a count), desc, filter (a function of the row), skip (rows passed over first),
-- after (the index entry to go on from). The second result is the entry the rows stop at
-- when `take` cut them short and the index holds more: the cursor of the next page.
local function scan(md, conds, opt)
  local eq, out, skipped = {}, {}, 0
  for _, c in ipairs(conds) do
    if not md.f[c[1]] then fail('Invalid', md.name .. ' has no field ' .. tostring(c[1])) end
    -- An operator this does not know is refused: read as another, it would pass rows it should not.
    if not OPERATORS[c[2]] then fail('Invalid', md.name .. ': no operator ' .. tostring(c[2])) end
    if c[2] == '==' then eq[c[1]] = c[3] end
  end
  local function keep(k, row)
    if not row then return end
    for _, c in ipairs(conds) do
      if not holds(row, c) then return end
    end
    if opt.filter and not opt.filter(row) then return end
    if skipped < (opt.skip or 0) then
      skipped = skipped + 1
      return
    end
    out[#out + 1] = { k, row }
  end
  local function covered(fields)
    for _, name in ipairs(fields) do
      if eq[name] == nil or eq[name] == NULL then return false end
    end
    return true
  end
  if covered(md.key) then
    local k = keyof(md, eq)
    keep(k, load(md, k))
    return out
  end
  for _, u in ipairs(md.u) do
    if covered(u.f) then
      local k = redis.call('HGET', u.at, (comps(u.f, eq)))
      if k then keep(k, load(md, k)) end
      return out
    end
  end
  -- The index with the longest run of equalities from its first field; then one whose
  -- first field has any condition.
  local best, run = nil, -1
  for _, x in ipairs(md.x) do
    local n = 0
    while x.f[n + 1] and eq[x.f[n + 1]] ~= nil do n = n + 1 end
    local first = false
    for _, c in ipairs(conds) do first = first or c[1] == x.f[1] end
    if (n > 0 or first or #conds == 0) and n > run then best, run = x, n end
  end
  if not best then
    fail('Invalid', md.name .. ': no key, unique value or index answers this query')
  end
  local prefix = {}
  for i = 1, run do prefix[i] = enc(eq[best.f[i]] ~= NULL and eq[best.f[i]] or nil) end
  prefix = table.concat(prefix)
  local lo, hi = '[' .. prefix, '(' .. prefix .. '\255'
  local nextf = best.f[run + 1]
  for _, c in ipairs(conds) do
    if c[1] == nextf and c[3] ~= NULL then
      local e = prefix .. enc(c[3])
      if c[2] == '>=' then lo = '[' .. e
      elseif c[2] == '>' then lo = '(' .. e .. '\255'
      elseif c[2] == '<' then hi = '(' .. e
      elseif c[2] == '<=' then hi = '(' .. e .. '\255' end
    end
  end
  if opt.after then
    -- A cursor of another query, or of this model before its index changed, is refused.
    if less(opt.after, lo:sub(2)) or less(hi:sub(2), opt.after) then
      fail('Invalid', md.name .. ': the cursor is not one of this query')
    end
    if opt.desc then hi = '(' .. opt.after else lo = '(' .. opt.after end
  end
  -- With `take` the range is read a batch at a time, so a page costs its own rows and not
  -- the range's; without it the whole range is one reply.
  local batch = opt.take and (opt.take + (opt.skip or 0) + 16)
  local last = nil
  while true do
    local members
    if opt.desc then
      members = batch and redis.call('ZREVRANGEBYLEX', best.at, hi, lo, 'LIMIT', 0, batch) or redis.call('ZREVRANGEBYLEX', best.at, hi, lo)
    else
      members = batch and redis.call('ZRANGEBYLEX', best.at, lo, hi, 'LIMIT', 0, batch) or redis.call('ZRANGEBYLEX', best.at, lo, hi)
    end
    for _, m in ipairs(members) do
      if opt.take and #out >= opt.take then return out, last end
      local k = m:sub(-5 - tonumber(m:sub(-5)), -6)
      local row = load(md, k)
      if not row or member(best, k, row) ~= m then
        redis.call('ZREM', best.at, m)
      else
        keep(k, row)
      end
      last = m
    end
    if not batch or #members < batch then return out end
    if opt.desc then hi = '(' .. last else lo = '(' .. last end
  end
end

local function insert(md, row, replace)
  for name, text in pairs(row) do check(md, name, text) end
  fill(md, row)
  required(md, row)
  local k = keyof(md, row)
  local old = load(md, k)
  if old and not replace then fail('Conflict', md.name .. ': a row with this key exists') end
  taken(md, k, row)
  parents(md, row)
  row['@v'] = old and old['@v']
  write(md, k, row, old)
  return row
end

-- patch: field to its new value, NULL for null.
local function update(md, k, old, patch)
  local row = {}
  for name, text in pairs(old) do row[name] = text end
  for name, text in pairs(patch) do
    check(md, name, text)
    if text == NULL then text = nil end
    for _, key in ipairs(md.key) do
      if key == name and (text == nil or enc(text) ~= enc(old[name])) then
        fail('Invalid', named(md, name) .. ': a key is not updated')
      end
    end
    row[name] = text
  end
  required(md, row)
  taken(md, k, row)
  parents(md, row)
  write(md, k, row, old)
  return row
end

-- Removes the row and what its relations say goes with it: rows that must stop it are
-- looked for first, so nothing is removed when one does.
local function delete(md, k, row)
  local gone, cut, seen = {}, {}, {}
  local function visit(md, k, row)
    if seen[md.p .. ':' .. k] then return end
    seen[md.p .. ':' .. k] = true
    gone[#gone + 1] = { md, k, row }
    for _, kid in ipairs(md.kids) do
      local child, conds = M[kid.m], {}
      for i, name in ipairs(kid.f) do conds[i] = { name, '==', row[md.key[i]] } end
      for _, hit in ipairs(scan(child, conds, {})) do
        if kid.on == 'Restrict' then
          fail('Constraint', md.name .. ': a ' .. kid.m .. ' still refers to this row')
        elseif kid.on == 'Cascade' then
          visit(child, hit[1], hit[2])
        else
          cut[#cut + 1] = { child, hit[1], hit[2], kid.f }
        end
      end
    end
  end
  visit(md, k, row)
  for _, c in ipairs(cut) do
    if not seen[c[1].p .. ':' .. c[2]] then
      local patch = {}
      for _, name in ipairs(c[4]) do patch[name] = NULL end
      update(c[1], c[2], load(c[1], c[2]), patch)
    end
  end
  for _, g in ipairs(gone) do
    unindex(g[1], g[2], g[3])
    redis.call('DEL', g[1].p .. ':' .. g[2])
  end
end

-- A row as a reply: field, value, field, value; a null field is left out.
local function reply(md, row)
  local flat = {}
  for _, name in ipairs(md.order) do
    if row[name] then
      flat[#flat + 1] = name
      flat[#flat + 1] = row[name]
    end
  end
  return flat
end

-- Reads `names` from `args` starting at `at`, checked, as a row.
local function given(md, names, args, at)
  local row = {}
  for i, name in ipairs(names) do
    local text = args[at + i - 1]
    check(md, name, text)
    if text ~= nil and text ~= NULL then row[name] = text end
  end
  return row
end

-- The key a call names: the values of the key fields, in the model's order.
local function keyed(md, args, at)
  return keyof(md, given(md, md.key, args, at))
end

local function conditions(shape, args, at)
  local conds = {}
  for i, w in ipairs(shape.w or {}) do conds[i] = { w[1], w[2], args[at + i - 1] or NULL } end
  return conds
end

-- A newer write of an action than the one the row holds, or holds the memory of.
local function newer(md, k, v)
  local held = redis.call('HGET', md.p .. ':' .. k, '@v') or redis.call('GET', md.p .. '@gone:' .. k)
  return not held or less(encint(digits(held)), encint(digits(v)))
end
-- How long a removed row's version is remembered, in seconds. An older write of an action
-- that arrives later than this after a newer delete would bring the row back.
local GONE = 7 * 24 * 3600

local ops = {}

-- shape.f: the fields given; shape.rand: 16 random bytes in hex.
function ops.set(md, shape, args)
  insert(md, given(md, shape.f or {}, args, 3), true)
  return redis.status_reply('OK')
end
function ops.create(md, shape, args)
  return reply(md, insert(md, given(md, shape.f or {}, args, 3), false))
end
function ops.get(md, shape, args)
  local row = load(md, keyed(md, args, 3))
  return row and reply(md, row) or false
end
function ops.delete(md, shape, args)
  local k = keyed(md, args, 3)
  local row = load(md, k)
  if not row then return 0 end
  delete(md, k, row)
  return 1
end
-- The key's values, then the values of shape.f.
function ops.update(md, shape, args)
  local k = keyed(md, args, 3)
  local old = load(md, k)
  if not old then return false end
  local patch = {}
  for i, name in ipairs(shape.f or {}) do patch[name] = args[2 + #md.key + i] or NULL end
  return reply(md, update(md, k, old, patch))
end
local function whole(n, least)
  return type(n) == 'number' and n >= least and n == math.floor(n) and n < EXACT
end
-- shape.w: {field, operator} pairs whose values follow; shape.take; shape.desc. A model with
-- @@paging(offset) takes shape.skip; one with @@paging(cursor) takes shape.page, with the
-- cursor of the page before as the value after the conditions', and answers the rows and
-- the next cursor, or none at the end.
function ops.find(md, shape, args)
  local conds = conditions(shape, args, 3)
  local opt = { take = shape.take, desc = shape.desc }
  if shape.take ~= nil and not whole(shape.take, 1) then fail('Invalid', md.name .. ': take is a whole number, 1 or more') end
  if shape.skip ~= nil then
    local max = md.page and md.page.max
    if not max then fail('Invalid', md.name .. ' has no @@paging(offset): it takes no skip') end
    if shape.page then fail('Invalid', md.name .. ': a query pages by a cursor or by skip, not both') end
    if not whole(shape.skip, 0) or not shape.take or shape.skip + shape.take > max then
      fail('Invalid', md.name .. ': skip needs take, and skip + take is at most ' .. max)
    end
    opt.skip = shape.skip
  end
  if shape.page then
    if not (md.page and md.page.cursor) then fail('Invalid', md.name .. ' has no @@paging(cursor)') end
    if not shape.take then fail('Invalid', md.name .. ': a page needs take') end
    local after = args[3 + #conds]
    if after ~= nil and after ~= '' then opt.after = unhex(md, after) end
  end
  local hits, last = scan(md, conds, opt)
  local rows = {}
  for i, hit in ipairs(hits) do rows[i] = reply(md, hit[2]) end
  if shape.page then return { rows, last and tohex(last) or false } end
  return rows
end
function ops.count(md, shape, args)
  return #scan(md, conditions(shape, args, 3), {})
end
function ops.ttl(md, shape, args)
  return redis.call('TTL', md.p .. ':' .. keyed(md, args, 3))
end
-- shape.seconds, or none to keep the row for good.
function ops.expire(md, shape, args)
  local at = md.p .. ':' .. keyed(md, args, 3)
  if shape.seconds then return redis.call('EXPIRE', at, shape.seconds) end
  redis.call('PERSIST', at)
  return redis.call('EXISTS', at)
end
-- A write an action queued: shape.op is "set" (shape.f, then the values) or "delete" (the
-- key's values); shape.v is its version. It is made only when it is newer than what the
-- row holds, so writes that arrive out of order, or twice, leave the same row.
function ops.apply(md, shape, args)
  local v = digits(tostring(shape.v))
  if shape.op == 'set' then
    local row = given(md, shape.f or {}, args, 3)
    fill(md, row)
    required(md, row)
    local k = keyof(md, row)
    if not newer(md, k, v) then return 0 end
    local old = load(md, k)
    taken(md, k, row)
    parents(md, row)
    row['@v'] = v
    write(md, k, row, old)
    redis.call('DEL', md.p .. '@gone:' .. k)
    return 1
  end
  local k = keyed(md, args, 3)
  if not newer(md, k, v) then return 0 end
  local row = load(md, k)
  if row then delete(md, k, row) end
  redis.call('SET', md.p .. '@gone:' .. k, v, 'EX', GONE)
  return 1
end
-- For `udb push`: writes the unique values and index entries of the rows whose keys follow.
function ops.reindex(md, shape, args)
  for i = 3, #args do
    local row = load(md, args[i])
    if row then
      taken(md, args[i], row)
      index(md, args[i], row)
    end
  end
  return #args - 2
end
-- For `udb push`: a renamed field, in the rows whose keys follow.
function ops.refield(md, shape, args)
  for i = 3, #args do
    local at = md.p .. ':' .. args[i]
    local text = redis.call('HGET', at, shape.from)
    if text then
      redis.call('HSET', at, shape.to, text)
      redis.call('HDEL', at, shape.from)
    end
  end
  return #args - 2
end

local function register(name)
  local op = ops[name]
  redis.register_function('__LIB___' .. name, function(_, args)
    local md = M[args[1]]
    if not md then fail('Invalid', 'the library has no model ' .. tostring(args[1]) .. ': run udb push') end
    local ok, shape = pcall(cjson.decode, args[2] or '{}')
    if not ok or type(shape) ~= 'table' then fail('Invalid', 'the call is not one this library reads') end
    -- A push that changes what is indexed rebuilds it; nothing reads a half-built index.
    if name ~= 'reindex' and name ~= 'refield' and redis.call('HEXISTS', META, 'building') == 1 then
      fail('Busy', 'udb push is rebuilding the indexes of this datasource')
    end
    seed, drawn = shape.rand, 0
    return op(md, shape, args)
  end)
end
register('set')
register('create')
register('get')
register('delete')
register('update')
register('find')
register('count')
register('ttl')
register('expire')
register('apply')
register('reindex')
register('refield')

-- What compiled routines are written with. Values are Lua's own there: a number, a string,
-- a boolean, nil for null. An integer is exact or the call fails.
local function exact(n)
  if n ~= n or n >= EXACT or n <= -EXACT or n ~= math.floor(n) then fail('Range', 'integer out of exact range') end
  return n
end
local function dec(text)
  local t, body = tag(text)
  if t == nil then return nil end
  if t == 'Text' then return cjson.decode(text).Text end
  if t == 'Uuid' then return uuid(text) end
  if t == 'Bool' then return body == 'true' end
  return exact(tonumber(digits(body)))
end
local function encv(t, v)
  if v == nil then return nil end
  if t == 'Text' then return cjson.encode({ Text = tostring(v) }) end
  if t == 'Bool' then return v and '{"Bool":true}' or '{"Bool":false}' end
  if t == 'Uuid' then
    local hex, bytes = tostring(v):gsub('%-', ''), {}
    if #hex ~= 32 or not hex:match('^%x+$') then fail('Invalid', 'expected a UUID') end
    for i = 1, 16 do bytes[i] = tostring(tonumber(hex:sub(i * 2 - 1, i * 2), 16)) end
    return '{"Uuid":[' .. table.concat(bytes, ',') .. ']}'
  end
  return '{"' .. t .. '":' .. string.format('%.0f', exact(v)) .. '}'
end
local function fld(row, name)
  return dec(row and row[name])
end
local function truthy(v)
  return v == true
end
-- Comparisons and arithmetic give null when a side is null, as in SQL.
local function cmp(op, a, b)
  if a == nil or b == nil then return nil end
  if op == '==' then return a == b end
  if op == '!=' then return a ~= b end
  if type(a) == 'boolean' then a, b = a and 1 or 0, b and 1 or 0 end
  if type(a) == 'string' then
    if op == '<' then return less(a, b) elseif op == '<=' then return not less(b, a) elseif op == '>' then return less(b, a) else return not less(a, b) end
  end
  if op == '<' then return a < b elseif op == '<=' then return a <= b elseif op == '>' then return a > b else return a >= b end
end
local function isnull(a, yes)
  return (a == nil) == yes
end
local function num(op, a, b)
  if a == nil or b == nil then return nil end
  if op == '+' then return exact(a + b) end
  if op == '-' then return exact(a - b) end
  if op == '*' then return exact(a * b) end
  if b == 0 then fail('Range', 'division by zero') end
  local q = a / b
  q = q < 0 and math.ceil(q) or math.floor(q)
  if op == '/' then return q end
  return a - q * b
end
local function l_and(a, b)
  if a == false or b == false then return false end
  if a == nil or b == nil then return nil end
  return true
end
local function l_or(a, b)
  if a == true or b == true then return true end
  if a == nil or b == nil then return nil end
  return false
end
local function l_not(a)
  if a == nil then return nil end
  return not a
end
local function coalesce(...)
  for i = 1, select('#', ...) do
    local v = select(i, ...)
    if v ~= nil then return v end
  end
  return nil
end
local function length(s)
  if s == nil then return nil end
  return select(2, s:gsub('[^\128-\191]', ''))
end
local function concat(...)
  local out = {}
  for i = 1, select('#', ...) do
    local v = select(i, ...)
    if v ~= nil then out[#out + 1] = tostring(v) end
  end
  return table.concat(out)
end
local function abs(n)
  return n and exact(math.abs(n))
end
local function micros()
  return tonumber(now())
end
local function seconds()
  return tonumber(redis.call('TIME')[1])
end
-- The rows of a query in the order of their keys, as a loop over rows runs.
local function ordered(md, hits)
  for _, hit in ipairs(hits) do hit[3] = comps(md.key, hit[2]) end
  table.sort(hits, function(a, b) return less(a[3], b[3]) end)
  return hits
end
local function agg(kind, hits, value)
  local out = nil
  for _, hit in ipairs(hits) do
    local v = value(hit[2])
    if v ~= nil then
      if out == nil then out = v
      elseif kind == 'sum' then out = exact(out + v)
      elseif kind == 'min' then if cmp('<', v, out) then out = v end
      elseif cmp('>', v, out) then out = v end
    end
  end
  return out
end
-- A compiled routine as a function of the library: its arguments are the random bytes and
-- then each parameter's value; its result is a value, or nothing. A chunked one (a loop
-- with `chunk`) takes one more, where the call before it stopped, and answers where this
-- one did, or nothing at the end: the client calls it again until then.
local function routine(name, types, result, body, chunked)
  redis.register_function('__LIB___fn_' .. name, function(_, args)
    if redis.call('HEXISTS', META, 'building') == 1 then
      fail('Busy', 'udb push is rebuilding the indexes of this datasource')
    end
    seed, drawn = args[1], 0
    local values = {}
    for i, t in ipairs(types) do
      local text = args[i + 1]
      local got = tag(text)
      if got ~= nil and got ~= t then fail('Invalid', name .. ': argument ' .. i .. ' is ' .. got .. ', not ' .. t) end
      values[i] = dec(text)
    end
    if chunked then
      local from = args[#types + 2]
      if from ~= nil and from ~= '' then values[#types + 1] = unhex({ name = name }, from) end
      local stopped = body(unpack(values, 1, #types + 1))
      return stopped and tohex(stopped) or false
    end
    local out = body(unpack(values, 1, #types))
    if result and out ~= nil then return encv(result, out) end
    return false
  end)
end
