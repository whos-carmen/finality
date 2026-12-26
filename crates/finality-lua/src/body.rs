//! `mob:turn_body` and `mob:hold_body`: what a goal asks of the body of its standing mob.
//!
//! The mob's own movement does it (`Mob::order_body`). Clients work out the body of a mob for themselves, from its head
//! and its walk, so while an order holds they are sent where the body is. Vanilla's clients are not, and show their own.
use mlua::{Scope, Table};

/// Turn toward a yaw by at most so many degrees a tick, or keep the body where it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Order {
    Hold,
    Turn { toward: f32, step: f32 },
}

pub(crate) fn install<'s, 'env: 's>(
    scope: &'s Scope<'s, 'env>,
    mob: &Table,
    order: impl Fn(Order) + Clone + 's,
) -> mlua::Result<()> {
    let turn = order.clone();
    mob.set(
        "turn_body",
        scope.create_function(move |_, (_, toward, step): (Table, f32, Option<f32>)| {
            let step = step.unwrap_or(10.0);
            if !toward.is_finite() || !(step > 0.0 && step <= 180.0) {
                return Err(mlua::Error::runtime("turn_body requires a finite yaw and a speed greater than 0 and at most 180"));
            }
            turn(Order::Turn { toward, step });
            Ok(())
        })?,
    )?;
    mob.set("hold_body", scope.create_function(move |_, _: Table| Ok(order(Order::Hold)))?)
}
