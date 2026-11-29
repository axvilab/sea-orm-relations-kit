//! Relations for [SeaORM](https://www.sea-ql.org/SeaORM/) that it does not have out of
//! the box, with the operations that make them practical.
//!
//! - **Polymorphic relations**, where a child row points at an owner that can be one of
//!   several entities (`commentable_type` + `commentable_id`): [`Morph`] for one-to-one
//!   and one-to-many, with the child resolving its owner through [`morph_target!`];
//!   [`MorphToMany`] for many-to-many through a pivot; [`Morphable`] names each owner
//!   entity.
//! - **Pivot operations** for polymorphic and plain ([`BelongsToMany`]) many-to-many:
//!   `attach`, `detach`, `sync`, `sync_without_detaching`, `toggle`,
//!   `update_pivot`, ordered pivots and extra pivot columns.
//! - **Eager loading and counts** without N+1: `load_for`, `count_for`.
//! - **Filters** as conditions for any query: owners that have (or lack) matching
//!   related rows, children whose owner matches a query, owners with all given keys.
//! - **Migrations**: [`schema`] builds the polymorphic columns and their index.
//!
//! Polymorphic columns cannot have a foreign key, so the database cannot clean up
//! after a deleted owner. Call `delete_for` / `detach_all` in the owner's delete hook,
//! or `delete_orphans` from a scheduled task.

mod key;
mod morph;
mod pivot;
pub mod schema;
mod target;

pub use key::Key;
pub use morph::{Morph, Morphable};
pub use pivot::{BelongsToMany, Changes, MorphToMany, Morphed, PivotOwner, PivotRelation, Plain};
pub use target::MorphTarget;

/// Used by [`morph_target!`]; not part of the public API.
#[doc(hidden)]
pub mod __private {
    pub use crate::target::{find_by_keys, unknown_type};
    pub use sea_orm::{ConnectionTrait, DbErr, EntityTrait, Value};
}
