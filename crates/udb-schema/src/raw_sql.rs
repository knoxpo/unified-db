//! `sql $$ CREATE … $$`: a function, procedure or trigger in PostgreSQL's own language, kept
//! and sent as written. Only its header is read here, to name what it makes; PostgreSQL checks
//! the rest when the schema is pushed.
use serde::{Deserialize, Serialize};

/// One `sql` block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawSql {
    pub kind: RawKind,
    /// The object's name as PostgreSQL stores it: folded to lower case unless quoted.
    pub name: String,
    /// A trigger's table: its schema when named, and its name.
    pub table: Option<(Option<String>, String)>,
    /// What decides whether a change needs a drop first: the header before the body, with
    /// spacing and case outside quotes made uniform.
    pub header: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RawKind {
    Function,
    Procedure,
    Trigger,
}

#[derive(Debug, PartialEq)]
enum Word {
    /// A keyword or unquoted name, folded to lower case.
    Bare(String),
    /// A `"quoted"` name, as written.
    Quoted(String),
    /// A string, a dollar-quoted body or a number: kept out of the header's names.
    Literal(String),
    Sym(char),
}

/// The words outside comments, strings and bodies. A `;` anywhere but at the end is refused:
/// a block makes one object.
fn words(text: &str) -> Result<Vec<Word>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let rest = |i: usize| chars[i..].iter().collect::<String>();
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '-' && chars.get(i + 1) == Some(&'-') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            let end = rest(i + 2).find("*/").ok_or("a comment is not closed")?;
            i += 2 + rest(i + 2)[..end].chars().count() + 2;
        } else if c == '\'' {
            let start = i;
            i += 1;
            loop {
                match chars.get(i) {
                    Some('\'') if chars.get(i + 1) == Some(&'\'') => i += 2,
                    Some('\'') => break,
                    Some(_) => i += 1,
                    None => return Err("a string is not closed".into()),
                }
            }
            i += 1;
            out.push(Word::Literal(chars[start..i].iter().collect()));
        } else if c == '"' {
            let start = i + 1;
            i += 1;
            while chars.get(i).is_some_and(|c| *c != '"') {
                i += 1;
            }
            if i >= chars.len() {
                return Err("a quoted name is not closed".into());
            }
            out.push(Word::Quoted(chars[start..i].iter().collect()));
            i += 1;
        } else if c == '$' {
            let mut j = i + 1;
            while chars
                .get(j)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
            {
                j += 1;
            }
            if chars.get(j) != Some(&'$') {
                return Err("`$` starts a dollar-quoted body".into());
            }
            let tag: String = chars[i..=j].iter().collect();
            let after = rest(j + 1);
            let end = after.find(&tag).ok_or(format!("{tag} is not closed"))?;
            i = j + 1 + after[..end].chars().count() + tag.chars().count();
            out.push(Word::Literal(after[..end].to_string()));
        } else if c.is_alphanumeric() || c == '_' {
            let start = i;
            while chars
                .get(i)
                .is_some_and(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
            {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            match c.is_ascii_digit() {
                true => out.push(Word::Literal(word)),
                false => out.push(Word::Bare(word.to_lowercase())),
            }
        } else {
            out.push(Word::Sym(c));
            i += 1;
        }
    }
    if let Some(at) = out.iter().position(|w| *w == Word::Sym(';')) {
        if at + 1 != out.len() {
            return Err("holds more than one statement".into());
        }
        out.pop();
    }
    Ok(out)
}

/// A name, possibly `schema.name`: the schema and the name.
fn name(words: &[Word], at: &mut usize) -> Result<(Option<String>, String), String> {
    let one = |w: Option<&Word>| match w {
        Some(Word::Bare(n)) | Some(Word::Quoted(n)) => Some(n.clone()),
        _ => None,
    };
    let first = one(words.get(*at)).ok_or("expected a name")?;
    *at += 1;
    if words.get(*at) == Some(&Word::Sym('.')) {
        let second = one(words.get(*at + 1)).ok_or("expected a name after `.`")?;
        *at += 2;
        return Ok((Some(first), second));
    }
    Ok((None, first))
}

/// Reads the header of one `sql` block.
pub fn read(text: &str) -> Result<RawSql, String> {
    let words = words(text)?;
    let bare = |at: usize, w: &str| words.get(at) == Some(&Word::Bare(w.into()));
    if !bare(0, "create") {
        return Err("starts with CREATE FUNCTION, CREATE PROCEDURE or CREATE TRIGGER".into());
    }
    let mut at = 1;
    let replace = bare(at, "or") && bare(at + 1, "replace");
    if replace {
        at += 2;
    }
    if bare(at, "constraint") {
        at += 1;
    }
    let kind = match &words.get(at) {
        Some(Word::Bare(w)) if w == "function" => RawKind::Function,
        Some(Word::Bare(w)) if w == "procedure" => RawKind::Procedure,
        Some(Word::Bare(w)) if w == "trigger" => RawKind::Trigger,
        _ => return Err("makes a FUNCTION, PROCEDURE or TRIGGER".into()),
    };
    at += 1;
    let (schema, object) = name(&words, &mut at)?;
    let mut table = None;
    if kind == RawKind::Trigger {
        if schema.is_some() {
            return Err("a trigger's name takes no schema; it belongs to its table".into());
        }
        let on = (at..words.len())
            .find(|&i| bare(i, "on"))
            .ok_or("a trigger names its table after ON")?;
        let mut at = on + 1;
        table = Some(name(&words, &mut at)?);
    } else if schema.as_deref().is_some_and(|s| s != "public") {
        return Err("a function or procedure is made in schema public".into());
    } else if !replace {
        // A changed body is replaced in place, as a routine's is.
        return Err("a function or procedure is CREATE OR REPLACE".into());
    }
    // The header: up to the body, which follows AS, or BEGIN ATOMIC / RETURN in SQL's form.
    let end = words
        .iter()
        .position(|w| matches!(w, Word::Bare(b) if b == "as" || b == "begin" || b == "return"))
        .unwrap_or(words.len());
    let header = words[..end]
        .iter()
        .map(|w| match w {
            Word::Bare(b) => b.clone(),
            Word::Quoted(q) => format!("\"{q}\""),
            Word::Literal(l) => l.clone(),
            Word::Sym(c) => c.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ");
    Ok(RawSql {
        kind,
        name: object,
        table,
        header,
        text: text.trim().to_string(),
    })
}

/// A dollar-quote tag that does not occur in `text`, to print it with.
pub fn tag(text: &str) -> String {
    let mut n = 0;
    loop {
        let tag = match n {
            0 => "$sql$".to_string(),
            n => format!("$sql{n}$"),
        };
        if !text.contains(&tag) {
            return tag;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_names_the_object_and_a_body_is_not_read() {
        let f = read(
            "CREATE OR REPLACE FUNCTION public.Team_Tree(root text) RETURNS SETOF text \
             LANGUAGE plpgsql AS $$ BEGIN EXECUTE 'SELECT 1; SELECT 2'; END $$;",
        )
        .unwrap();
        assert_eq!((f.kind, f.name.as_str()), (RawKind::Function, "team_tree"));
        assert!(
            f.header.ends_with("returns setof text language plpgsql"),
            "{}",
            f.header
        );
        // The body's semicolons and quotes are inside its dollar quotes.
        let t = read("create trigger \"Touch\" before update on app.\"Task\" for each row execute function touch()").unwrap();
        assert_eq!(t.name, "Touch");
        assert_eq!(t.table, Some((Some("app".into()), "Task".into())));
        let p = read("CREATE OR REPLACE PROCEDURE p() LANGUAGE sql BEGIN ATOMIC SELECT 1; END")
            .unwrap_err();
        assert!(p.contains("more than one statement"), "{p}");
    }

    #[test]
    fn anything_but_one_function_procedure_or_trigger_is_refused() {
        for (text, message) in [
            ("DROP TABLE t", "starts with CREATE"),
            ("CREATE TABLE t (a int)", "makes a FUNCTION"),
            (
                "CREATE OR REPLACE FUNCTION f() RETURNS int AS $$ SELECT 1 $$; DROP TABLE t",
                "more than one",
            ),
            (
                "CREATE FUNCTION f() RETURNS int AS $$ SELECT 1 $$",
                "CREATE OR REPLACE",
            ),
            (
                "CREATE OR REPLACE FUNCTION app.f() RETURNS int AS $$ SELECT 1 $$",
                "schema public",
            ),
            (
                "CREATE TRIGGER t BEFORE INSERT FOR EACH ROW EXECUTE FUNCTION f()",
                "after ON",
            ),
            (
                "CREATE OR REPLACE FUNCTION f() RETURNS int AS $x$ SELECT 1",
                "is not closed",
            ),
        ] {
            let err = read(text).unwrap_err();
            assert!(err.contains(message), "{text}: {err}");
        }
    }
}
