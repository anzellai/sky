//! The modelled primitives: the kernels a resolved Sky program reaches
//! through an operator, a Prelude name (`Res::Kernel`) or a stdlib alias
//! (`name = Ffi.kernel "List_map"`).
//!
//! Each one is written from the Go runtime's own definition
//! (`runtime-go/rt/rt.go`, `int_checked.go`, `kernel_twins.go`), not from
//! Elm's documentation: the oracle states what Sky means, and Sky's meaning
//! is the runtime's contract (checked Int arithmetic, total `//` and `%`,
//! `modBy` with the divisor's sign, code-point strings). Where the oracle
//! cannot be sure of the Go answer (Unicode case mapping, Float formatting)
//! the primitive stops with `Outside` instead of guessing.

use super::eval::{fail, outside, Ctl, Failure, Machine, Stop, Value};
use std::rc::Rc;

pub struct Prim {
    pub key: &'static str,
    pub arity: usize,
    pub run: fn(&mut Machine, Vec<Value>) -> Result<Ctl, Stop>,
}

/// The state of a higher-order primitive between two calls of its function.
pub enum Hof {
    Map {
        f: Value,
        items: Rc<Vec<Value>>,
        idx: usize,
        acc: Vec<Value>,
    },
    IndexedMap {
        f: Value,
        items: Rc<Vec<Value>>,
        idx: usize,
        acc: Vec<Value>,
    },
    Map2 {
        f: Value,
        a: Rc<Vec<Value>>,
        b: Rc<Vec<Value>>,
        idx: usize,
        acc: Vec<Value>,
    },
    Filter {
        f: Value,
        items: Rc<Vec<Value>>,
        idx: usize,
        acc: Vec<Value>,
    },
    FilterMap {
        f: Value,
        items: Rc<Vec<Value>>,
        idx: usize,
        acc: Vec<Value>,
    },
    ConcatMap {
        f: Value,
        items: Rc<Vec<Value>>,
        idx: usize,
        acc: Vec<Value>,
    },
    /// Right to left: `idx` counts down.
    Foldr {
        f: Value,
        items: Rc<Vec<Value>>,
        idx: usize,
    },
}

fn ret(v: Value) -> Result<Ctl, Stop> {
    Ok(Ctl::Ret(v))
}

fn int(v: &Value, what: &str) -> Result<i64, Stop> {
    match v {
        Value::Int(n) => Ok(*n),
        _ => outside(format!("{what}: expected an Int, got a {}", v.kind())),
    }
}

fn string(v: &Value, what: &str) -> Result<Rc<str>, Stop> {
    match v {
        Value::Str(s) => Ok(s.clone()),
        _ => outside(format!("{what}: expected a String, got a {}", v.kind())),
    }
}

fn list(v: &Value, what: &str) -> Result<Rc<Vec<Value>>, Stop> {
    match v {
        Value::List(xs) => Ok(xs.clone()),
        _ => outside(format!("{what}: expected a List, got a {}", v.kind())),
    }
}

fn boolean(v: &Value, what: &str) -> Result<bool, Stop> {
    match v {
        Value::Bool(b) => Ok(*b),
        _ => outside(format!("{what}: expected a Bool, got a {}", v.kind())),
    }
}

fn finite(f: f64, what: &str) -> Result<Ctl, Stop> {
    if f.is_finite() {
        ret(Value::Float(f))
    } else {
        // The Go runtime keeps a non-finite Float as a value; what it prints
        // or how it compares later is not modelled.
        outside(format!("{what} gave a non-finite Float"))
    }
}

// ── equality and order ──────────────────────────────────────────────────────

/// Structural equality (`rt.Eq`'s deepEq) over the modelled values.
pub fn equal(a: &Value, b: &Value) -> Result<bool, Stop> {
    Ok(match (a, b) {
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x == y,
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Chr(x), Value::Chr(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Unit, Value::Unit) => true,
        (Value::List(x), Value::List(y)) | (Value::Tuple(x), Value::Tuple(y)) => {
            if x.len() != y.len() {
                return Ok(false);
            }
            for (p, q) in x.iter().zip(y.iter()) {
                if !equal(p, q)? {
                    return Ok(false);
                }
            }
            true
        }
        (Value::Record(x), Value::Record(y)) => {
            if x.len() != y.len() {
                return Ok(false);
            }
            for ((k1, v1), (k2, v2)) in x.iter().zip(y.iter()) {
                if k1 != k2 || !equal(v1, v2)? {
                    return Ok(false);
                }
            }
            true
        }
        (Value::Ctor(x), Value::Ctor(y)) => {
            let same = match (x.def, y.def) {
                (Some(p), Some(q)) => p == q,
                _ => x.name == y.name,
            };
            if !same || x.args.len() != y.args.len() {
                return Ok(false);
            }
            for (p, q) in x.args.iter().zip(y.args.iter()) {
                if !equal(p, q)? {
                    return Ok(false);
                }
            }
            true
        }
        _ => return outside(format!("== between a {} and a {}", a.kind(), b.kind())),
    })
}

/// `compare` over Int, Float, String (byte order, as Go's `<`) and Char.
fn order(a: &Value, b: &Value) -> Result<std::cmp::Ordering, Stop> {
    Ok(match (a, b) {
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Str(x), Value::Str(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Value::Chr(x), Value::Chr(y)) => x.cmp(y),
        (Value::Float(x), Value::Float(y)) => match x.partial_cmp(y) {
            Some(o) => o,
            None => return outside("an order of NaN"),
        },
        _ => {
            return outside(format!(
                "an order of a {} and a {} (only Int, Float, String and Char are modelled)",
                a.kind(),
                b.kind()
            ))
        }
    })
}

// ── Basics ──────────────────────────────────────────────────────────────────

fn add(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    match (&a[0], &a[1]) {
        (Value::Int(x), Value::Int(y)) => match x.checked_add(*y) {
            Some(n) => ret(Value::Int(n)),
            None => fail(Failure::NumericOverflow, format!("{x} + {y}")),
        },
        (Value::Float(x), Value::Float(y)) => finite(x + y, "+"),
        _ => outside("+ of other values"),
    }
}

fn sub(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    match (&a[0], &a[1]) {
        (Value::Int(x), Value::Int(y)) => match x.checked_sub(*y) {
            Some(n) => ret(Value::Int(n)),
            None => fail(Failure::NumericOverflow, format!("{x} - {y}")),
        },
        (Value::Float(x), Value::Float(y)) => finite(x - y, "-"),
        _ => outside("- of other values"),
    }
}

fn mul(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    match (&a[0], &a[1]) {
        (Value::Int(x), Value::Int(y)) => match x.checked_mul(*y) {
            Some(n) => ret(Value::Int(n)),
            None => fail(Failure::NumericOverflow, format!("{x} * {y}")),
        },
        (Value::Float(x), Value::Float(y)) => finite(x * y, "*"),
        _ => outside("* of other values"),
    }
}

/// Float `/` (`rt.Div` / `DivF`): a zero divisor of either sign is the
/// classified DivisionByZero.
fn fdiv(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    match (&a[0], &a[1]) {
        (Value::Float(_), Value::Float(y)) if *y == 0.0 => {
            fail(Failure::DivisionByZero, "Float / 0")
        }
        (Value::Float(x), Value::Float(y)) => finite(x / y, "/"),
        _ => outside("/ of other values"),
    }
}

/// `//` (`DivInt`): total, `n // 0` is 0; `minInt // -1` is NumericOverflow.
fn idiv(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let (x, y) = (int(&a[0], "//")?, int(&a[1], "//")?);
    if y == 0 {
        return ret(Value::Int(0));
    }
    match x.checked_div(y) {
        Some(n) => ret(Value::Int(n)),
        None => fail(Failure::NumericOverflow, format!("{x} // {y}")),
    }
}

/// `%` (`rt.Rem`): Go's truncated remainder, `n % 0` is 0, and
/// `minInt % -1` is 0 (Go defines it).
fn rem(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let (x, y) = (int(&a[0], "%")?, int(&a[1], "%")?);
    if y == 0 {
        return ret(Value::Int(0));
    }
    ret(Value::Int(x.checked_rem(y).unwrap_or(0)))
}

/// `^` over Int (`powInt`, exp >= 0, checked).
fn pow(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let (base, exp) = match (&a[0], &a[1]) {
        (Value::Int(b), Value::Int(e)) => (*b, *e),
        _ => return outside("^ of Floats"),
    };
    if exp < 0 {
        return outside("Int ^ a negative exponent");
    }
    let (mut result, mut base, mut exp) = (1i64, base, exp);
    while exp > 0 {
        if exp & 1 == 1 {
            result = match result.checked_mul(base) {
                Some(r) => r,
                None => return fail(Failure::NumericOverflow, "^"),
            };
        }
        exp >>= 1;
        if exp > 0 {
            base = match base.checked_mul(base) {
                Some(b) => b,
                None => return fail(Failure::NumericOverflow, "^"),
            };
        }
    }
    ret(Value::Int(result))
}

/// `modBy divisor n` (`Basics_modByT`): 0 for a zero divisor, else the
/// remainder takes the divisor's sign.
fn mod_by(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let (d, n) = (int(&a[0], "modBy")?, int(&a[1], "modBy")?);
    if d == 0 {
        return ret(Value::Int(0));
    }
    let mut r = n.checked_rem(d).unwrap_or(0);
    if (r < 0 && d > 0) || (r > 0 && d < 0) {
        r += d;
    }
    ret(Value::Int(r))
}

fn eq(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(Value::Bool(equal(&a[0], &a[1])?))
}
fn neq(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(Value::Bool(!equal(&a[0], &a[1])?))
}
fn lt(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(Value::Bool(order(&a[0], &a[1])?.is_lt()))
}
fn gt(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(Value::Bool(order(&a[0], &a[1])?.is_gt()))
}
fn le(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(Value::Bool(order(&a[0], &a[1])?.is_le()))
}
fn ge(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(Value::Bool(order(&a[0], &a[1])?.is_ge()))
}

/// `++`: String or List.
fn append(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    match (&a[0], &a[1]) {
        (Value::Str(x), Value::Str(y)) => ret(Value::str(&format!("{x}{y}"))),
        (Value::List(x), Value::List(y)) => {
            let mut v = (**x).clone();
            v.extend(y.iter().cloned());
            ret(Value::list(v))
        }
        _ => outside("++ of other values"),
    }
}

fn not(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(Value::Bool(!boolean(&a[0], "not")?))
}
fn identity(_: &mut Machine, mut a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(a.remove(0))
}
fn always(_: &mut Machine, mut a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(a.remove(0))
}
fn tuple_at(v: &Value, i: usize, what: &str) -> Result<Ctl, Stop> {
    match v {
        Value::Tuple(xs) if xs.len() == 2 => ret(xs[i].clone()),
        _ => outside(format!("{what} of a {}", v.kind())),
    }
}
fn fst(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    tuple_at(&a[0], 0, "fst")
}
fn snd(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    tuple_at(&a[0], 1, "snd")
}
/// `clamp lo hi n` (`Basics_clamp`, Int).
fn clamp(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let (lo, hi, n) = (
        int(&a[0], "clamp")?,
        int(&a[1], "clamp")?,
        int(&a[2], "clamp")?,
    );
    ret(Value::Int(if n < lo {
        lo
    } else if n > hi {
        hi
    } else {
        n
    }))
}
fn to_float(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(Value::Float(int(&a[0], "toFloat")? as f64))
}

// ── List ────────────────────────────────────────────────────────────────────

fn cons(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let tail = list(&a[1], "::")?;
    let mut v = Vec::with_capacity(tail.len() + 1);
    v.push(a[0].clone());
    v.extend(tail.iter().cloned());
    ret(Value::list(v))
}

fn map(m: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let items = list(&a[1], "List.map")?;
    if items.is_empty() {
        return ret(Value::list(Vec::new()));
    }
    let first = items[0].clone();
    m.call_then(
        Hof::Map {
            f: a[0].clone(),
            items,
            idx: 0,
            acc: Vec::new(),
        },
        a[0].clone(),
        vec![first],
    )
}

fn indexed_map(m: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let items = list(&a[1], "List.indexedMap")?;
    if items.is_empty() {
        return ret(Value::list(Vec::new()));
    }
    let first = items[0].clone();
    m.call_then(
        Hof::IndexedMap {
            f: a[0].clone(),
            items,
            idx: 0,
            acc: Vec::new(),
        },
        a[0].clone(),
        vec![Value::Int(0), first],
    )
}

fn map2(m: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let xs = list(&a[1], "List.map2")?;
    let ys = list(&a[2], "List.map2")?;
    if xs.is_empty() || ys.is_empty() {
        return ret(Value::list(Vec::new()));
    }
    let args = vec![xs[0].clone(), ys[0].clone()];
    m.call_then(
        Hof::Map2 {
            f: a[0].clone(),
            a: xs,
            b: ys,
            idx: 0,
            acc: Vec::new(),
        },
        a[0].clone(),
        args,
    )
}

fn filter(m: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let items = list(&a[1], "List.filter")?;
    if items.is_empty() {
        return ret(Value::list(Vec::new()));
    }
    let first = items[0].clone();
    m.call_then(
        Hof::Filter {
            f: a[0].clone(),
            items,
            idx: 0,
            acc: Vec::new(),
        },
        a[0].clone(),
        vec![first],
    )
}

fn filter_map(m: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let items = list(&a[1], "List.filterMap")?;
    if items.is_empty() {
        return ret(Value::list(Vec::new()));
    }
    let first = items[0].clone();
    m.call_then(
        Hof::FilterMap {
            f: a[0].clone(),
            items,
            idx: 0,
            acc: Vec::new(),
        },
        a[0].clone(),
        vec![first],
    )
}

fn concat_map(m: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let items = list(&a[1], "List.concatMap")?;
    if items.is_empty() {
        return ret(Value::list(Vec::new()));
    }
    let first = items[0].clone();
    m.call_then(
        Hof::ConcatMap {
            f: a[0].clone(),
            items,
            idx: 0,
            acc: Vec::new(),
        },
        a[0].clone(),
        vec![first],
    )
}

/// `List.foldr f z xs`: `f x acc` from the right.
fn foldr(m: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let items = list(&a[2], "List.foldr")?;
    if items.is_empty() {
        return ret(a[1].clone());
    }
    let idx = items.len() - 1;
    let args = vec![items[idx].clone(), a[1].clone()];
    m.call_then(
        Hof::Foldr {
            f: a[0].clone(),
            items,
            idx,
        },
        a[0].clone(),
        args,
    )
}

/// The next call of a higher-order primitive, given its function's last
/// result `v`.
pub fn hof_step(m: &mut Machine, h: Hof, v: Value) -> Result<Ctl, Stop> {
    match h {
        Hof::Map {
            f,
            items,
            idx,
            mut acc,
        } => {
            acc.push(v);
            let idx = idx + 1;
            if idx == items.len() {
                return ret(Value::list(acc));
            }
            let x = items[idx].clone();
            m.call_then(
                Hof::Map {
                    f: f.clone(),
                    items,
                    idx,
                    acc,
                },
                f,
                vec![x],
            )
        }
        Hof::IndexedMap {
            f,
            items,
            idx,
            mut acc,
        } => {
            acc.push(v);
            let idx = idx + 1;
            if idx == items.len() {
                return ret(Value::list(acc));
            }
            let x = items[idx].clone();
            m.call_then(
                Hof::IndexedMap {
                    f: f.clone(),
                    items,
                    idx,
                    acc,
                },
                f,
                vec![Value::Int(idx as i64), x],
            )
        }
        Hof::Map2 {
            f,
            a,
            b,
            idx,
            mut acc,
        } => {
            acc.push(v);
            let idx = idx + 1;
            if idx == a.len() || idx == b.len() {
                return ret(Value::list(acc));
            }
            let args = vec![a[idx].clone(), b[idx].clone()];
            m.call_then(
                Hof::Map2 {
                    f: f.clone(),
                    a,
                    b,
                    idx,
                    acc,
                },
                f,
                args,
            )
        }
        Hof::Filter {
            f,
            items,
            idx,
            mut acc,
        } => {
            if boolean(&v, "List.filter")? {
                acc.push(items[idx].clone());
            }
            let idx = idx + 1;
            if idx == items.len() {
                return ret(Value::list(acc));
            }
            let x = items[idx].clone();
            m.call_then(
                Hof::Filter {
                    f: f.clone(),
                    items,
                    idx,
                    acc,
                },
                f,
                vec![x],
            )
        }
        Hof::FilterMap {
            f,
            items,
            idx,
            mut acc,
        } => {
            match &v {
                Value::Ctor(c) if &*c.name == "Just" && c.args.len() == 1 => {
                    acc.push(c.args[0].clone())
                }
                Value::Ctor(c) if &*c.name == "Nothing" => {}
                _ => return outside("List.filterMap: the function did not return a Maybe"),
            }
            let idx = idx + 1;
            if idx == items.len() {
                return ret(Value::list(acc));
            }
            let x = items[idx].clone();
            m.call_then(
                Hof::FilterMap {
                    f: f.clone(),
                    items,
                    idx,
                    acc,
                },
                f,
                vec![x],
            )
        }
        Hof::ConcatMap {
            f,
            items,
            idx,
            mut acc,
        } => {
            acc.extend(list(&v, "List.concatMap")?.iter().cloned());
            let idx = idx + 1;
            if idx == items.len() {
                return ret(Value::list(acc));
            }
            let x = items[idx].clone();
            m.call_then(
                Hof::ConcatMap {
                    f: f.clone(),
                    items,
                    idx,
                    acc,
                },
                f,
                vec![x],
            )
        }
        Hof::Foldr { f, items, idx } => {
            if idx == 0 {
                return ret(v);
            }
            let idx = idx - 1;
            let args = vec![items[idx].clone(), v];
            m.call_then(
                Hof::Foldr {
                    f: f.clone(),
                    items,
                    idx,
                },
                f,
                args,
            )
        }
    }
}

fn reverse(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let mut v = (*list(&a[0], "List.reverse")?).clone();
    v.reverse();
    ret(Value::list(v))
}

/// `List.take` / `List.drop` (`rt.List_take` / `List_drop`): a negative
/// count is 0, a count past the end is the length.
fn take(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let n = int(&a[0], "List.take")?;
    let xs = list(&a[1], "List.take")?;
    let n = n.clamp(0, xs.len() as i64) as usize;
    ret(Value::list(xs[..n].to_vec()))
}
fn drop(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let n = int(&a[0], "List.drop")?;
    let xs = list(&a[1], "List.drop")?;
    let n = n.clamp(0, xs.len() as i64) as usize;
    ret(Value::list(xs[n..].to_vec()))
}

fn list_append(m: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    list(&a[0], "List.append")?;
    append(m, a)
}

fn concat(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let mut out = Vec::new();
    for x in list(&a[0], "List.concat")?.iter() {
        out.extend(list(x, "List.concat")?.iter().cloned());
    }
    ret(Value::list(out))
}

/// `List.range lo hi` (`List_rangeT`): empty when hi < lo; a span past the
/// Int range is NumericOverflow (`rangeLen`). A range longer than the
/// oracle holds is outside the subset.
fn range(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let (lo, hi) = (int(&a[0], "List.range")?, int(&a[1], "List.range")?);
    if hi < lo {
        return ret(Value::list(Vec::new()));
    }
    let span = (hi as i128) - (lo as i128);
    if span >= i64::MAX as i128 {
        return fail(Failure::NumericOverflow, format!("List.range {lo} {hi}"));
    }
    if span > 1_000_000 {
        return outside("a List.range of more than a million elements");
    }
    ret(Value::list((lo..=hi).map(Value::Int).collect()))
}

/// `List.repeat n x`: no element for n <= 0.
fn repeat(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let n = int(&a[0], "List.repeat")?;
    if n > 1_000_000 {
        return outside("a List.repeat of more than a million elements");
    }
    ret(Value::list(vec![a[1].clone(); n.max(0) as usize]))
}

fn zip(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let (xs, ys) = (list(&a[0], "List.zip")?, list(&a[1], "List.zip")?);
    ret(Value::list(
        xs.iter()
            .zip(ys.iter())
            .map(|(x, y)| Value::Tuple(Rc::new(vec![x.clone(), y.clone()])))
            .collect(),
    ))
}

fn is_empty(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(Value::Bool(list(&a[0], "List.isEmpty")?.is_empty()))
}

fn length(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(Value::Int(list(&a[0], "List.length")?.len() as i64))
}

// ── String (code points, as the runtime counts) ─────────────────────────────

fn from_int(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(Value::str(&int(&a[0], "String.fromInt")?.to_string()))
}
fn str_length(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(Value::Int(
        string(&a[0], "String.length")?.chars().count() as i64
    ))
}
fn str_is_empty(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(Value::Bool(string(&a[0], "String.isEmpty")?.is_empty()))
}
fn str_append(m: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    string(&a[0], "String.append")?;
    append(m, a)
}
fn str_concat(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let mut s = String::new();
    for x in list(&a[0], "String.concat")?.iter() {
        s.push_str(&string(x, "String.concat")?);
    }
    ret(Value::str(&s))
}
fn str_join(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let sep = string(&a[0], "String.join")?;
    let parts: Vec<Rc<str>> = list(&a[1], "String.join")?
        .iter()
        .map(|x| string(x, "String.join"))
        .collect::<Result<_, _>>()?;
    let parts: Vec<&str> = parts.iter().map(|p| &**p).collect();
    ret(Value::str(&parts.join(&sep)))
}
/// `String.reverse` reverses code points (`[]rune`).
fn str_reverse(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    ret(Value::str(
        &string(&a[0], "String.reverse")?
            .chars()
            .rev()
            .collect::<String>(),
    ))
}
/// ASCII only: Go's `strings.ToUpper` and Rust's Unicode case maps differ
/// outside ASCII (`ß`), so a non-ASCII string is outside the subset.
fn ascii_only(s: &str, what: &str) -> Result<(), Stop> {
    if s.is_ascii() {
        Ok(())
    } else {
        outside(format!("{what} of a non-ASCII string"))
    }
}
fn to_upper(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let s = string(&a[0], "String.toUpper")?;
    ascii_only(&s, "String.toUpper")?;
    ret(Value::str(&s.to_ascii_uppercase()))
}
fn to_lower(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let s = string(&a[0], "String.toLower")?;
    ascii_only(&s, "String.toLower")?;
    ret(Value::str(&s.to_ascii_lowercase()))
}
/// `strings.TrimSpace` over ASCII: tab, newline, vertical tab, form feed,
/// carriage return, space.
fn trim(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let s = string(&a[0], "String.trim")?;
    ascii_only(&s, "String.trim")?;
    ret(Value::str(s.trim_matches(|c| {
        matches!(c, '\t' | '\n' | '\x0b' | '\x0c' | '\r' | ' ')
    })))
}
fn contains(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let (sub, s) = (
        string(&a[0], "String.contains")?,
        string(&a[1], "String.contains")?,
    );
    ret(Value::Bool(s.contains(&*sub)))
}
fn starts_with(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let (p, s) = (
        string(&a[0], "String.startsWith")?,
        string(&a[1], "String.startsWith")?,
    );
    ret(Value::Bool(s.starts_with(&*p)))
}
fn ends_with(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let (p, s) = (
        string(&a[0], "String.endsWith")?,
        string(&a[1], "String.endsWith")?,
    );
    ret(Value::Bool(s.ends_with(&*p)))
}
/// `String.repeat n s`: "" for n <= 0.
fn str_repeat(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let n = int(&a[0], "String.repeat")?;
    let s = string(&a[1], "String.repeat")?;
    if n.saturating_mul(s.len() as i64) > 10_000_000 {
        return outside("a String.repeat of more than ten million bytes");
    }
    ret(Value::str(&s.repeat(n.max(0) as usize)))
}
fn chars_of(v: &Value, what: &str) -> Result<Vec<char>, Stop> {
    Ok(string(v, what)?.chars().collect())
}
/// `String.left n s`: the first n code points; "" for n <= 0.
fn left(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let n = int(&a[0], "String.left")?;
    let cs = chars_of(&a[1], "String.left")?;
    let n = n.clamp(0, cs.len() as i64) as usize;
    ret(Value::str(&cs[..n].iter().collect::<String>()))
}
/// `String.right n s`: the last n code points; "" for n <= 0.
fn right(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let n = int(&a[0], "String.right")?;
    let cs = chars_of(&a[1], "String.right")?;
    let n = n.clamp(0, cs.len() as i64) as usize;
    ret(Value::str(&cs[cs.len() - n..].iter().collect::<String>()))
}
/// `String.dropLeft n s`: s unchanged for n <= 0, "" past the length.
fn drop_left(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let n = int(&a[0], "String.dropLeft")?;
    let cs = chars_of(&a[1], "String.dropLeft")?;
    let n = n.clamp(0, cs.len() as i64) as usize;
    ret(Value::str(&cs[n..].iter().collect::<String>()))
}
fn drop_right(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let n = int(&a[0], "String.dropRight")?;
    let cs = chars_of(&a[1], "String.dropRight")?;
    let n = n.clamp(0, cs.len() as i64) as usize;
    ret(Value::str(&cs[..cs.len() - n].iter().collect::<String>()))
}
fn from_char(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    match &a[0] {
        Value::Chr(c) => ret(Value::str(&c.to_string())),
        v => outside(format!("String.fromChar of a {}", v.kind())),
    }
}

/// `String.toInt` (`strconv.Atoi` after `strings.TrimSpace`): an optional
/// sign and decimal digits in the Int range, else Nothing. A non-ASCII
/// string is outside the subset (TrimSpace trims Unicode spaces).
fn to_int(_: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let s = string(&a[0], "String.toInt")?;
    ascii_only(&s, "String.toInt")?;
    let t = s.trim_matches(|c| matches!(c, '\t' | '\n' | '\x0b' | '\x0c' | '\r' | ' '));
    let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
    let ok = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    ret(match t.parse::<i64>() {
        Ok(n) if ok => Value::ctor("Just", vec![Value::Int(n)]),
        _ => Value::ctor("Nothing", Vec::new()),
    })
}

/// A bind line's `andThen` over a Maybe or a Result value.
fn bind_and_then(m: &mut Machine, a: Vec<Value>) -> Result<Ctl, Stop> {
    let (f, v) = (a[0].clone(), &a[1]);
    let Value::Ctor(c) = v else {
        return outside(format!("a bind line over a {}", v.kind()));
    };
    match (&*c.name, c.args.len()) {
        ("Just", 1) | ("Ok", 1) => m.apply(f, vec![c.args[0].clone()]),
        ("Nothing", 0) | ("Err", 1) => ret(v.clone()),
        _ => outside(format!("a bind line over constructor {}", c.name)),
    }
}

macro_rules! prims {
    ($($key:literal => $arity:literal, $f:path;)*) => {
        pub static PRIMS: &[Prim] = &[$(Prim { key: $key, arity: $arity, run: $f },)*];
    };
}

prims! {
    "Basics_add" => 2, add;
    "Basics_sub" => 2, sub;
    "Basics_mul" => 2, mul;
    "Basics_fdiv" => 2, fdiv;
    "Basics_idiv" => 2, idiv;
    "Basics_mod" => 2, rem;
    "Basics_pow" => 2, pow;
    "Basics_modBy" => 2, mod_by;
    "Basics_eq" => 2, eq;
    "Basics_neq" => 2, neq;
    "Basics_lt" => 2, lt;
    "Basics_gt" => 2, gt;
    "Basics_le" => 2, le;
    "Basics_ge" => 2, ge;
    "Basics_append" => 2, append;
    "Basics_not" => 1, not;
    "Basics_identity" => 1, identity;
    "Basics_always" => 2, always;
    "Basics_fst" => 1, fst;
    "Basics_snd" => 1, snd;
    "Basics_clamp" => 3, clamp;
    "Basics_toFloat" => 1, to_float;
    "List_cons" => 2, cons;
    "List_map" => 2, map;
    "List_indexedMap" => 2, indexed_map;
    "List_map2" => 3, map2;
    "List_filter" => 2, filter;
    "List_filterMap" => 2, filter_map;
    "List_concatMap" => 2, concat_map;
    "List_foldr" => 3, foldr;
    "List_reverse" => 1, reverse;
    "List_take" => 2, take;
    "List_drop" => 2, drop;
    "List_append" => 2, list_append;
    "List_concat" => 1, concat;
    "List_range" => 2, range;
    "List_repeat" => 2, repeat;
    "List_zip" => 2, zip;
    "List_isEmpty" => 1, is_empty;
    "List_length" => 1, length;
    "String_fromInt" => 1, from_int;
    "String_length" => 1, str_length;
    "String_isEmpty" => 1, str_is_empty;
    "String_append" => 2, str_append;
    "String_concat" => 1, str_concat;
    "String_join" => 2, str_join;
    "String_reverse" => 1, str_reverse;
    "String_toUpper" => 1, to_upper;
    "String_toLower" => 1, to_lower;
    "String_trim" => 1, trim;
    "String_contains" => 2, contains;
    "String_startsWith" => 2, starts_with;
    "String_endsWith" => 2, ends_with;
    "String_repeat" => 2, str_repeat;
    "String_left" => 2, left;
    "String_right" => 2, right;
    "String_dropLeft" => 2, drop_left;
    "String_dropRight" => 2, drop_right;
    "String_fromChar" => 1, from_char;
    "String_toInt" => 1, to_int;
    "BindAndThen" => 2, bind_and_then;
}

pub fn lookup(key: &str) -> Option<&'static Prim> {
    PRIMS.iter().find(|p| p.key == key)
}
