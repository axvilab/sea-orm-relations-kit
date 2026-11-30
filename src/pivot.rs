//! Many-to-many relations through a pivot table, plain and polymorphic, with the
//! operations to change them: attach, detach, sync, toggle and updating pivot columns.

use std::collections::{HashMap, HashSet};
use std::marker::PhantomData;

use sea_orm::{
    sea_query::{Expr, ExprTrait, JoinType},
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DbErr,
    EntityTrait, ModelTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait, Select, UpdateMany,
    Value,
};

use crate::key::{primary_column, require_key, values_for, Key};
use crate::morph::{count_by_key, keys_of, Morph, Morphable};

/// Marks a plain many-to-many relation: [`BelongsToMany`].
#[derive(Clone, Copy, Debug)]
pub struct Plain;

/// Marks a polymorphic many-to-many relation: [`MorphToMany`].
#[derive(Clone, Copy, Debug)]
pub struct Morphed;

/// An entity that can own rows of a pivot relation of kind `K`: any entity for
/// [`Plain`], a [`Morphable`] one for [`Morphed`].
pub trait PivotOwner<K>: EntityTrait {
    /// The value for the pivot's `*_type` column, if the relation has one.
    fn morph_type() -> Option<&'static str>;
}

impl<E: EntityTrait> PivotOwner<Plain> for E {
    fn morph_type() -> Option<&'static str> {
        None
    }
}

impl<E: Morphable> PivotOwner<Morphed> for E {
    fn morph_type() -> Option<&'static str> {
        Some(E::MORPH_TYPE)
    }
}

/// A plain many-to-many relation: `users ↔ roles` through `role_user (user_id, role_id)`.
pub type BelongsToMany<P, R> = PivotRelation<P, R, Plain>;

/// A polymorphic many-to-many relation: posts and videos ↔ tags through
/// `taggables (tag_id, taggable_type, taggable_id)`.
pub type MorphToMany<P, R> = PivotRelation<P, R, Morphed>;

/// A many-to-many relation from owners to `R` through the pivot entity `P`.
///
/// Use it as [`BelongsToMany`] or [`MorphToMany`], declared once as a constant:
///
/// ```
/// # mod tags { use sea_orm::entity::prelude::*;
/// #   #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
/// #   #[sea_orm(table_name = "tags")]
/// #   pub struct Model { #[sea_orm(primary_key)] pub id: i32 }
/// #   #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)] pub enum Relation {}
/// #   impl ActiveModelBehavior for ActiveModel {} }
/// # mod taggables { use sea_orm::entity::prelude::*;
/// #   #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
/// #   #[sea_orm(table_name = "taggables")]
/// #   pub struct Model {
/// #     #[sea_orm(primary_key, auto_increment = false)] pub tag_id: i32,
/// #     #[sea_orm(primary_key, auto_increment = false)] pub taggable_type: String,
/// #     #[sea_orm(primary_key, auto_increment = false)] pub taggable_id: i64,
/// #     pub position: i32 }
/// #   #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)] pub enum Relation {}
/// #   impl ActiveModelBehavior for ActiveModel {} }
/// use sea_orm_relations_kit::{Morph, MorphToMany};
///
/// pub const TAGS: MorphToMany<taggables::Entity, tags::Entity> = MorphToMany::new(
///     Morph::new(taggables::Column::TaggableType, taggables::Column::TaggableId),
///     taggables::Column::TagId,
/// )
/// .ordered_by(taggables::Column::Position);
/// ```
///
/// Writes run several statements (read the pivot, delete, insert); run them in a
/// transaction when they must be atomic. Pivot rows are written in bulk, so the
/// pivot entity's own hooks do not run.
#[derive(Clone, Copy, Debug)]
pub struct PivotRelation<P: EntityTrait, R: EntityTrait, K> {
    owner_column: P::Column,
    type_column: Option<P::Column>,
    related_column: P::Column,
    order_column: Option<P::Column>,
    marker: PhantomData<fn() -> (R, K)>,
}

/// What a sync or toggle changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Keys newly attached.
    pub attached: Vec<Key>,
    /// Keys detached.
    pub detached: Vec<Key>,
    /// Keys that stayed but moved to a new position.
    pub updated: Vec<Key>,
}

impl<P: EntityTrait, R: EntityTrait> PivotRelation<P, R, Plain> {
    /// `owner_column` points at the owner, `related_column` at `R`.
    pub const fn new(owner_column: P::Column, related_column: P::Column) -> Self {
        Self {
            owner_column,
            type_column: None,
            related_column,
            order_column: None,
            marker: PhantomData,
        }
    }
}

impl<P: EntityTrait, R: EntityTrait> PivotRelation<P, R, Morphed> {
    /// `morph` holds the owner's type and key, `related_column` points at `R`.
    pub const fn new(morph: Morph<P>, related_column: P::Column) -> Self {
        Self {
            owner_column: morph.id_column(),
            type_column: Some(morph.type_column()),
            related_column,
            order_column: None,
            marker: PhantomData,
        }
    }
}

impl<P: EntityTrait, R: EntityTrait> PivotRelation<P, R, Morphed>
where
    P::Model: Sync,
    P::ActiveModel: Send,
    R::Model: Sync,
{
    /// The owners of type `O` attached to `related`: the posts of a tag.
    ///
    /// # Errors
    ///
    /// When `related` has no key, or it does not fit the pivot column.
    pub fn owners_of<O: Morphable>(&self, related: &R::Model) -> Result<Select<O>, DbErr> {
        self.inverse::<O>().find_for(related)
    }

    /// The owners of type `O` of many related rows, in one query each for the pivot
    /// and the owners.
    ///
    /// # Errors
    ///
    /// On a database error, or when a key does not fit its column.
    pub async fn load_owners_of<O, Db>(
        &self,
        db: &Db,
        related: &[R::Model],
    ) -> Result<Vec<Vec<O::Model>>, DbErr>
    where
        O: Morphable,
        Db: ConnectionTrait,
    {
        self.inverse::<O>().load_for(db, related).await
    }

    /// How many owners of type `O` each related row has.
    ///
    /// # Errors
    ///
    /// On a database error, or when a key does not fit its column.
    pub async fn count_owners_of<O, Db>(
        &self,
        db: &Db,
        related: &[R::Model],
    ) -> Result<Vec<u64>, DbErr>
    where
        O: Morphable,
        Db: ConnectionTrait,
    {
        self.inverse::<O>().count_for(db, related).await
    }

    /// For queries on `R`: rows attached to at least one owner `owners` matches.
    pub fn related_of<O: Morphable>(&self, owners: Select<O>) -> Condition {
        self.inverse::<O>().owners_with::<R>(owners)
    }

    /// The same pivot seen from `R`, with `O` as the related side.
    fn inverse<O: Morphable>(&self) -> Inverse<P, R, O> {
        Inverse {
            owner_column: self.related_column,
            type_filter: self.type_column.map(|column| (column, O::MORPH_TYPE)),
            related_column: self.owner_column,
            marker: PhantomData,
        }
    }
}

impl<P: EntityTrait, R: EntityTrait, K> PivotRelation<P, R, K> {
    /// Keeps the attached rows in order by `column`, an integer column of the pivot:
    /// new rows go last, [`sync`](Self::sync) writes the order it is given.
    #[must_use]
    pub const fn ordered_by(mut self, column: P::Column) -> Self {
        self.order_column = Some(column);
        self
    }

    /// The pivot's column pointing at the owner.
    pub const fn owner_column(&self) -> P::Column {
        self.owner_column
    }

    /// The pivot's column pointing at `R`.
    pub const fn related_column(&self) -> P::Column {
        self.related_column
    }

    /// The pivot's order column, if any.
    pub const fn order_column(&self) -> Option<P::Column> {
        self.order_column
    }
}

impl<P: EntityTrait, R: EntityTrait, K> PivotRelation<P, R, K>
where
    P::Model: Sync,
    P::ActiveModel: Send,
    R::Model: Sync,
{
    /// `WHERE type = 'post'` for a polymorphic pivot, nothing for a plain one.
    fn scope<O: PivotOwner<K>>(&self) -> Condition {
        match (self.type_column, O::morph_type()) {
            (Some(column), Some(morph_type)) => Condition::all().add(column.eq(morph_type)),
            _ => Condition::all(),
        }
    }

    /// The pivot rows of the owner with `key`.
    fn of_key<O: PivotOwner<K>>(&self, key: &Key) -> Result<Condition, DbErr> {
        let value = key.to_value_for(self.owner_column)?;
        Ok(self.scope::<O>().add(self.owner_column.eq(value)))
    }

    /// For queries on `P`: the pivot rows of `owner`.
    ///
    /// # Errors
    ///
    /// When `owner` has no key, or it does not fit the pivot column.
    pub fn pivot_of<O>(&self, owner: &O) -> Result<Condition, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>>,
    {
        self.of_key::<O::Entity>(&require_key(owner)?)
    }

    // ---- Reading -----------------------------------------------------------------

    /// The related rows of `owner`, in pivot order, ready to filter and run.
    ///
    /// # Errors
    ///
    /// When `owner` has no key, or it does not fit the pivot column.
    pub fn find_for<O>(&self, owner: &O) -> Result<Select<R>, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>>,
    {
        let mut select = R::find();
        QueryTrait::query(&mut select).join(
            JoinType::InnerJoin,
            P::default(),
            Expr::col((P::default(), self.related_column))
                .equals((R::default(), primary_column::<R>())),
        );
        let select = select.filter(self.pivot_of(owner)?);
        Ok(match self.order_column {
            Some(column) => select.order_by_asc(column),
            None => select,
        })
    }

    /// The keys of `owner`'s related rows, in pivot order.
    ///
    /// # Errors
    ///
    /// On a database error, or when `owner`'s key does not fit the pivot column.
    pub async fn keys_for<O, Db>(&self, db: &Db, owner: &O) -> Result<Vec<Key>, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>> + Sync,
        Db: ConnectionTrait,
    {
        let rows = self.rows::<O::Entity, _>(db, &require_key(owner)?).await?;
        Ok(rows
            .iter()
            .filter_map(|row| self.related_key(row))
            .collect())
    }

    /// The pivot rows of `owner`, in pivot order, to read extra pivot columns.
    ///
    /// # Errors
    ///
    /// On a database error, or when `owner`'s key does not fit the pivot column.
    pub async fn pivots_for<O, Db>(&self, db: &Db, owner: &O) -> Result<Vec<P::Model>, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>> + Sync,
        Db: ConnectionTrait,
    {
        self.rows::<O::Entity, _>(db, &require_key(owner)?).await
    }

    /// The related rows of many owners, two queries in all, each list in pivot order.
    ///
    /// # Errors
    ///
    /// On a database error, or when an owner's key does not fit the pivot column.
    pub async fn load_for<O, Db>(&self, db: &Db, owners: &[O]) -> Result<Vec<Vec<R::Model>>, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>> + Sync,
        Db: ConnectionTrait,
    {
        self.load_for_with(db, owners, R::find()).await
    }

    /// [`load_for`](Self::load_for) keeping only the related rows `related` matches.
    ///
    /// # Errors
    ///
    /// On a database error, or when an owner's key does not fit the pivot column.
    pub async fn load_for_with<O, Db>(
        &self,
        db: &Db,
        owners: &[O],
        related: Select<R>,
    ) -> Result<Vec<Vec<R::Model>>, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>> + Sync,
        Db: ConnectionTrait,
    {
        let keys = owners
            .iter()
            .map(require_key)
            .collect::<Result<Vec<_>, _>>()?;
        load(
            db,
            &Edge::<P> {
                owner_column: self.owner_column,
                related_column: self.related_column,
                order_column: self.order_column,
                scope: self.scope::<O::Entity>(),
            },
            &keys,
            related,
        )
        .await
    }

    /// How many related rows each owner has, in one `GROUP BY` query; `0` for none.
    ///
    /// # Errors
    ///
    /// On a database error, or when an owner's key does not fit the pivot column.
    pub async fn count_for<O, Db>(&self, db: &Db, owners: &[O]) -> Result<Vec<u64>, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>> + Sync,
        Db: ConnectionTrait,
    {
        let keys = owners
            .iter()
            .map(require_key)
            .collect::<Result<Vec<_>, _>>()?;
        count::<P, _>(db, self.owner_column, self.scope::<O::Entity>(), &keys).await
    }

    // ---- Writing -----------------------------------------------------------------

    /// Attaches `keys` to `owner`, skipping those already attached; new rows go last.
    /// Returns the keys that were attached, so calling it twice is safe.
    ///
    /// # Errors
    ///
    /// On a database error, or when a key does not fit its column.
    pub async fn attach<O, Db>(
        &self,
        db: &Db,
        owner: &O,
        keys: impl IntoIterator<Item = impl Into<Key>> + Send,
    ) -> Result<Vec<Key>, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>> + Sync,
        Db: ConnectionTrait,
    {
        self.attach_with(db, owner, keys, |_| Ok(())).await
    }

    /// [`attach`](Self::attach), filling extra pivot columns of each new row.
    ///
    /// # Errors
    ///
    /// On a database error, when a key does not fit its column, or when `fill` fails.
    pub async fn attach_with<O, Db, F>(
        &self,
        db: &Db,
        owner: &O,
        keys: impl IntoIterator<Item = impl Into<Key>> + Send,
        fill: F,
    ) -> Result<Vec<Key>, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>> + Sync,
        Db: ConnectionTrait,
        F: Fn(&mut P::ActiveModel) -> Result<(), DbErr> + Sync,
    {
        let owner_key = require_key(owner)?;
        let wanted = unique(keys);
        let existing = self.rows::<O::Entity, _>(db, &owner_key).await?;
        let attached: HashSet<Key> = existing
            .iter()
            .filter_map(|row| self.related_key(row))
            .collect();
        let new: Vec<Key> = wanted
            .into_iter()
            .filter(|key| !attached.contains(key))
            .collect();
        let next = self.last_position(&existing) + 1;
        self.insert::<O::Entity, _, _>(db, &owner_key, &new, next, &fill)
            .await?;
        Ok(new)
    }

    /// Detaches `keys` from `owner`; returns how many rows went.
    ///
    /// # Errors
    ///
    /// On a database error, or when a key does not fit its column.
    pub async fn detach<O, Db>(
        &self,
        db: &Db,
        owner: &O,
        keys: impl IntoIterator<Item = impl Into<Key>> + Send,
    ) -> Result<u64, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>> + Sync,
        Db: ConnectionTrait,
    {
        let keys = unique(keys);
        if keys.is_empty() {
            return Ok(0);
        }
        let result = P::delete_many()
            .filter(self.pivot_of(owner)?)
            .filter(
                self.related_column
                    .is_in(values_for(&keys, self.related_column)?),
            )
            .exec(db)
            .await?;
        Ok(result.rows_affected)
    }

    /// Detaches everything from `owner`, for its delete hook.
    ///
    /// # Errors
    ///
    /// On a database error, or when `owner`'s key does not fit the pivot column.
    pub async fn detach_all<O, Db>(&self, db: &Db, owner: &O) -> Result<u64, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>> + Sync,
        Db: ConnectionTrait,
    {
        let result = P::delete_many()
            .filter(self.pivot_of(owner)?)
            .exec(db)
            .await?;
        Ok(result.rows_affected)
    }

    /// Makes `keys`, in this order, exactly what `owner` has attached.
    ///
    /// # Errors
    ///
    /// On a database error, or when a key does not fit its column.
    pub async fn sync<O, Db>(
        &self,
        db: &Db,
        owner: &O,
        keys: impl IntoIterator<Item = impl Into<Key>> + Send,
    ) -> Result<Changes, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>> + Sync,
        Db: ConnectionTrait,
    {
        self.sync_with(db, owner, keys, |_| Ok(())).await
    }

    /// [`sync`](Self::sync), filling extra pivot columns of the newly attached rows.
    ///
    /// # Errors
    ///
    /// On a database error, when a key does not fit its column, or when `fill` fails.
    pub async fn sync_with<O, Db, F>(
        &self,
        db: &Db,
        owner: &O,
        keys: impl IntoIterator<Item = impl Into<Key>> + Send,
        fill: F,
    ) -> Result<Changes, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>> + Sync,
        Db: ConnectionTrait,
        F: Fn(&mut P::ActiveModel) -> Result<(), DbErr> + Sync,
    {
        let owner_key = require_key(owner)?;
        let wanted = unique(keys);
        let existing = self.rows::<O::Entity, _>(db, &owner_key).await?;
        let mut changes = Changes::default();

        let wanted_set: HashSet<&Key> = wanted.iter().collect();
        changes.detached = existing
            .iter()
            .filter_map(|row| self.related_key(row))
            .filter(|key| !wanted_set.contains(key))
            .collect();
        if !changes.detached.is_empty() {
            P::delete_many()
                .filter(self.of_key::<O::Entity>(&owner_key)?)
                .filter(
                    self.related_column
                        .is_in(values_for(&changes.detached, self.related_column)?),
                )
                .exec(db)
                .await?;
        }

        let positions: HashMap<Key, i64> = existing
            .iter()
            .filter_map(|row| Some((self.related_key(row)?, self.position(row))))
            .collect();
        for (index, key) in wanted.iter().enumerate() {
            let position = i64::try_from(index).unwrap_or(i64::MAX).saturating_add(1);
            match positions.get(key) {
                None => {
                    self.insert::<O::Entity, _, _>(
                        db,
                        &owner_key,
                        std::slice::from_ref(key),
                        position,
                        &fill,
                    )
                    .await?;
                    changes.attached.push(key.clone());
                }
                Some(&current) if self.order_column.is_some() && current != position => {
                    self.move_to::<O::Entity, _>(db, &owner_key, key, position)
                        .await?;
                    changes.updated.push(key.clone());
                }
                Some(_) => {}
            }
        }
        Ok(changes)
    }

    /// Attaches the `keys` not yet attached and keeps the rest, in their order.
    ///
    /// # Errors
    ///
    /// On a database error, or when a key does not fit its column.
    pub async fn sync_without_detaching<O, Db>(
        &self,
        db: &Db,
        owner: &O,
        keys: impl IntoIterator<Item = impl Into<Key>> + Send,
    ) -> Result<Changes, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>> + Sync,
        Db: ConnectionTrait,
    {
        let attached = self.attach(db, owner, keys).await?;
        Ok(Changes {
            attached,
            ..Changes::default()
        })
    }

    /// Detaches the `keys` that are attached and attaches the rest.
    ///
    /// # Errors
    ///
    /// On a database error, or when a key does not fit its column.
    pub async fn toggle<O, Db>(
        &self,
        db: &Db,
        owner: &O,
        keys: impl IntoIterator<Item = impl Into<Key>> + Send,
    ) -> Result<Changes, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>> + Sync,
        Db: ConnectionTrait,
    {
        let owner_key = require_key(owner)?;
        let keys = unique(keys);
        let existing = self.rows::<O::Entity, _>(db, &owner_key).await?;
        let attached: HashSet<Key> = existing
            .iter()
            .filter_map(|row| self.related_key(row))
            .collect();
        let (detached, new): (Vec<Key>, Vec<Key>) =
            keys.into_iter().partition(|key| attached.contains(key));

        if !detached.is_empty() {
            P::delete_many()
                .filter(self.of_key::<O::Entity>(&owner_key)?)
                .filter(
                    self.related_column
                        .is_in(values_for(&detached, self.related_column)?),
                )
                .exec(db)
                .await?;
        }
        let next = self.last_position(&existing) + 1;
        self.insert::<O::Entity, _, _>(db, &owner_key, &new, next, &|_| Ok(()))
            .await?;
        Ok(Changes {
            attached: new,
            detached,
            updated: Vec::new(),
        })
    }

    /// Updates the pivot row linking `owner` and `key`; returns how many rows changed:
    ///
    /// ```no_run
    /// # mod users { use sea_orm::entity::prelude::*;
    /// #   #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    /// #   #[sea_orm(table_name = "users")]
    /// #   pub struct Model { #[sea_orm(primary_key)] pub id: i32 }
    /// #   #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)] pub enum Relation {}
    /// #   impl ActiveModelBehavior for ActiveModel {} }
    /// # mod roles { use sea_orm::entity::prelude::*;
    /// #   #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    /// #   #[sea_orm(table_name = "roles")]
    /// #   pub struct Model { #[sea_orm(primary_key)] pub id: i32 }
    /// #   #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)] pub enum Relation {}
    /// #   impl ActiveModelBehavior for ActiveModel {} }
    /// # mod role_user { use sea_orm::entity::prelude::*;
    /// #   #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    /// #   #[sea_orm(table_name = "role_user")]
    /// #   pub struct Model {
    /// #     #[sea_orm(primary_key, auto_increment = false)] pub user_id: i32,
    /// #     #[sea_orm(primary_key, auto_increment = false)] pub role_id: i32,
    /// #     pub note: Option<String> }
    /// #   #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)] pub enum Relation {}
    /// #   impl ActiveModelBehavior for ActiveModel {} }
    /// use sea_orm::{sea_query::Expr, DatabaseConnection, DbErr};
    /// use sea_orm_relations_kit::BelongsToMany;
    ///
    /// const ROLES: BelongsToMany<role_user::Entity, roles::Entity> =
    ///     BelongsToMany::new(role_user::Column::UserId, role_user::Column::RoleId);
    ///
    /// async fn make_lead(db: &DatabaseConnection, user: &users::Model, role: &roles::Model) -> Result<(), DbErr> {
    ///     ROLES
    ///         .update_pivot(db, user, role.id, |update| {
    ///             update.col_expr(role_user::Column::Note, Expr::value("lead"))
    ///         })
    ///         .await?;
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// On a database error, or when a key does not fit its column.
    pub async fn update_pivot<O, Db, F>(
        &self,
        db: &Db,
        owner: &O,
        key: impl Into<Key> + Send,
        change: F,
    ) -> Result<u64, DbErr>
    where
        O: ModelTrait<Entity: PivotOwner<K>> + Sync,
        Db: ConnectionTrait,
        F: FnOnce(UpdateMany<P>) -> UpdateMany<P> + Send,
    {
        let key = key.into();
        let update = P::update_many().filter(self.pivot_of(owner)?).filter(
            self.related_column
                .eq(key.to_value_for(self.related_column)?),
        );
        Ok(change(update).exec(db).await?.rows_affected)
    }

    // ---- Filters -----------------------------------------------------------------

    /// For queries on `O`: owners attached to at least one row `related` matches; pass
    /// `R::find()` for owners with anything attached.
    pub fn owners_with<O: PivotOwner<K>>(&self, related: Select<R>) -> Condition {
        Condition::all().add(primary_column::<O>().in_subquery(self.owner_keys::<O>(Some(related))))
    }

    /// For queries on `O`: owners attached to no row `related` matches.
    pub fn owners_without<O: PivotOwner<K>>(&self, related: Select<R>) -> Condition {
        Condition::all()
            .add(primary_column::<O>().not_in_subquery(self.owner_keys::<O>(Some(related))))
    }

    /// For queries on `O`: owners attached to every one of `keys`.
    ///
    /// # Errors
    ///
    /// When a key does not fit the pivot column.
    pub fn owners_with_all<O: PivotOwner<K>>(
        &self,
        keys: impl IntoIterator<Item = impl Into<Key>> + Send,
    ) -> Result<Condition, DbErr> {
        let keys = unique(keys);
        if keys.is_empty() {
            return Ok(Condition::all());
        }
        let needed = i64::try_from(keys.len()).unwrap_or(i64::MAX);
        let subquery = P::find()
            .select_only()
            .column(self.owner_column)
            .filter(self.scope::<O>())
            .filter(
                self.related_column
                    .is_in(values_for(&keys, self.related_column)?),
            )
            .group_by(self.owner_column)
            .having(Expr::col(self.related_column).count_distinct().eq(needed))
            .into_query();
        Ok(Condition::all().add(primary_column::<O>().in_subquery(subquery)))
    }

    /// Deletes pivot rows of owners of type `O` that no longer exist.
    ///
    /// # Errors
    ///
    /// On a database error.
    pub async fn delete_orphans<O, Db>(&self, db: &Db) -> Result<u64, DbErr>
    where
        O: PivotOwner<K>,
        Db: ConnectionTrait,
    {
        let result = P::delete_many()
            .filter(self.scope::<O>())
            .filter(self.owner_column.not_in_subquery(keys_of(O::find())))
            .exec(db)
            .await?;
        Ok(result.rows_affected)
    }

    // ---- Internals ---------------------------------------------------------------

    /// `SELECT owner FROM pivot WHERE type = O AND related IN (related)`.
    fn owner_keys<O: PivotOwner<K>>(
        &self,
        related: Option<Select<R>>,
    ) -> sea_orm::sea_query::SelectStatement {
        let query = P::find()
            .select_only()
            .column(self.owner_column)
            .filter(self.scope::<O>())
            .filter(self.owner_column.is_not_null());
        match related {
            Some(related) => query.filter(self.related_column.in_subquery(keys_of(related))),
            None => query,
        }
        .into_query()
    }

    async fn rows<O: PivotOwner<K>, Db: ConnectionTrait>(
        &self,
        db: &Db,
        owner_key: &Key,
    ) -> Result<Vec<P::Model>, DbErr> {
        let query = P::find().filter(self.of_key::<O>(owner_key)?);
        match self.order_column {
            Some(column) => query.order_by_asc(column),
            None => query,
        }
        .all(db)
        .await
    }

    fn related_key(&self, row: &P::Model) -> Option<Key> {
        Key::from_value(&row.get(self.related_column))
    }

    fn position(&self, row: &P::Model) -> i64 {
        match self
            .order_column
            .map(|column| Key::from_value(&row.get(column)))
        {
            Some(Some(Key::Int(position))) => position,
            _ => 0,
        }
    }

    fn last_position(&self, rows: &[P::Model]) -> i64 {
        rows.iter().map(|row| self.position(row)).max().unwrap_or(0)
    }

    async fn insert<O, Db, F>(
        &self,
        db: &Db,
        owner_key: &Key,
        keys: &[Key],
        first_position: i64,
        fill: &F,
    ) -> Result<(), DbErr>
    where
        O: PivotOwner<K>,
        Db: ConnectionTrait,
        F: Fn(&mut P::ActiveModel) -> Result<(), DbErr> + Sync,
    {
        if keys.is_empty() {
            return Ok(());
        }
        let owner_value = owner_key.to_value_for(self.owner_column)?;
        let mut rows = Vec::with_capacity(keys.len());
        for (position, key) in (first_position..).zip(keys) {
            let mut row = <P::ActiveModel as ActiveModelBehavior>::new();
            row.try_set(self.owner_column, owner_value.clone())?;
            if let (Some(column), Some(morph_type)) = (self.type_column, O::morph_type()) {
                row.try_set(column, Value::String(Some(morph_type.to_string())))?;
            }
            row.try_set(self.related_column, key.to_value_for(self.related_column)?)?;
            if let Some(column) = self.order_column {
                row.try_set(column, Key::Int(position).to_value_for(column)?)?;
            }
            fill(&mut row)?;
            rows.push(row);
        }
        P::insert_many(rows).exec_without_returning(db).await?;
        Ok(())
    }

    async fn move_to<O: PivotOwner<K>, Db: ConnectionTrait>(
        &self,
        db: &Db,
        owner_key: &Key,
        key: &Key,
        position: i64,
    ) -> Result<(), DbErr> {
        let Some(column) = self.order_column else {
            return Ok(());
        };
        P::update_many()
            .col_expr(
                column,
                Expr::value(Key::Int(position).to_value_for(column)?),
            )
            .filter(self.of_key::<O>(owner_key)?)
            .filter(
                self.related_column
                    .eq(key.to_value_for(self.related_column)?),
            )
            .exec(db)
            .await?;
        Ok(())
    }
}

/// A polymorphic pivot seen from the related side: `tags → posts` through
/// `taggables`.
struct Inverse<P: EntityTrait, R: EntityTrait, O: EntityTrait> {
    owner_column: P::Column,
    type_filter: Option<(P::Column, &'static str)>,
    related_column: P::Column,
    marker: PhantomData<fn() -> (R, O)>,
}

impl<P: EntityTrait, R: EntityTrait, O: Morphable> Inverse<P, R, O>
where
    P::Model: Sync,
    R::Model: Sync,
{
    fn scope(&self) -> Condition {
        match self.type_filter {
            Some((column, morph_type)) => Condition::all().add(column.eq(morph_type)),
            None => Condition::all(),
        }
    }

    fn find_for(&self, related: &R::Model) -> Result<Select<O>, DbErr> {
        let key = require_key(related)?.to_value_for(self.owner_column)?;
        let owners = P::find()
            .select_only()
            .column(self.related_column)
            .filter(self.scope())
            .filter(self.owner_column.eq(key))
            .into_query();
        Ok(O::find().filter(primary_column::<O>().in_subquery(owners)))
    }

    async fn load_for<Db: ConnectionTrait>(
        &self,
        db: &Db,
        related: &[R::Model],
    ) -> Result<Vec<Vec<O::Model>>, DbErr> {
        let keys = related
            .iter()
            .map(require_key)
            .collect::<Result<Vec<_>, _>>()?;
        let edge = Edge::<P> {
            owner_column: self.owner_column,
            related_column: self.related_column,
            order_column: None,
            scope: self.scope(),
        };
        load(db, &edge, &keys, O::find()).await
    }

    async fn count_for<Db: ConnectionTrait>(
        &self,
        db: &Db,
        related: &[R::Model],
    ) -> Result<Vec<u64>, DbErr> {
        let keys = related
            .iter()
            .map(require_key)
            .collect::<Result<Vec<_>, _>>()?;
        count::<P, _>(db, self.owner_column, self.scope(), &keys).await
    }

    /// For queries on `R`: rows linked to at least one of `owners`.
    fn owners_with<T: EntityTrait>(&self, owners: Select<O>) -> Condition {
        let linked = P::find()
            .select_only()
            .column(self.owner_column)
            .filter(self.scope())
            .filter(self.related_column.in_subquery(keys_of(owners)))
            .into_query();
        Condition::all().add(primary_column::<T>().in_subquery(linked))
    }
}

/// One direction through a pivot table, for the shared loading code.
struct Edge<P: EntityTrait> {
    owner_column: P::Column,
    related_column: P::Column,
    order_column: Option<P::Column>,
    scope: Condition,
}

/// The rows of `T` linked to each of `keys`, in pivot order.
async fn load<P, T, Db>(
    db: &Db,
    edge: &Edge<P>,
    keys: &[Key],
    related: Select<T>,
) -> Result<Vec<Vec<T::Model>>, DbErr>
where
    P: EntityTrait,
    T: EntityTrait,
    Db: ConnectionTrait,
{
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let pivots = P::find().filter(edge.scope.clone()).filter(
        edge.owner_column
            .is_in(values_for(keys, edge.owner_column)?),
    );
    let pivots = match edge.order_column {
        Some(column) => pivots.order_by_asc(column),
        None => pivots,
    }
    .all(db)
    .await?;

    let links: Vec<(Key, Key)> = pivots
        .iter()
        .filter_map(|row| {
            let owner = Key::from_value(&row.get(edge.owner_column))?;
            let target = Key::from_value(&row.get(edge.related_column))?;
            Some((owner, target))
        })
        .collect();
    let targets: Vec<Key> = links.iter().map(|(_, target)| target.clone()).collect();
    if targets.is_empty() {
        return Ok(vec![Vec::new(); keys.len()]);
    }

    let column = primary_column::<T>();
    let rows: HashMap<Key, T::Model> = related
        .filter(column.is_in(values_for(&targets, column)?))
        .all(db)
        .await?
        .into_iter()
        .filter_map(|row| Key::of(&row).map(|key| (key, row)))
        .collect();

    let mut by_owner: HashMap<&Key, Vec<T::Model>> = HashMap::new();
    for (owner, target) in &links {
        if let Some(row) = rows.get(target) {
            by_owner.entry(owner).or_default().push(row.clone());
        }
    }
    Ok(keys
        .iter()
        .map(|key| by_owner.get(key).cloned().unwrap_or_default())
        .collect())
}

/// How many pivot rows each of `keys` has.
async fn count<P, Db>(
    db: &Db,
    owner_column: P::Column,
    scope: Condition,
    keys: &[Key],
) -> Result<Vec<u64>, DbErr>
where
    P: EntityTrait,
    Db: ConnectionTrait,
{
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let query = P::find()
        .select_only()
        .column_as(owner_column, "owner_key")
        .column_as(Expr::col(owner_column).count(), "total")
        .filter(scope)
        .filter(owner_column.is_in(values_for(keys, owner_column)?))
        .group_by(owner_column);
    count_by_key(db, query, keys).await
}

/// `keys` as [`Key`]s without duplicates, first occurrence kept.
fn unique(keys: impl IntoIterator<Item = impl Into<Key>>) -> Vec<Key> {
    let mut seen = HashSet::new();
    keys.into_iter()
        .map(Into::into)
        .filter(|key| seen.insert(key.clone()))
        .collect()
}
