# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project adheres to
[Semantic Versioning](https://semver.org/).

## [0.1.2] - 2026-12-01

### Changed

- Crate metadata: the homepage points to the crate's page on axvi.dev.

## [0.1.1] - 2026-12-01

### Changed

- Docs: the README and crate description describe the crate on its own, without comparisons
  to other frameworks.

## [0.1.0] - 2026-11-30

### Added

- `Key`: primary keys normalized across integer widths, strings and UUIDs (`with-uuid`),
  converted to each column's own type.
- Polymorphic one-to-one and one-to-many: `Morphable`, `Morph` with `associate` /
  `dissociate`, `find_for`, `load_for`, `count_for`, `aggregate_for`, `pick_for` /
  `latest_for` / `oldest_for`, `delete_for`, `delete_orphans`.
- The owner of a polymorphic child: `morph_target!`, `MorphTarget`, `owner`, `load_owners`.
- Many-to-many through a pivot, plain (`BelongsToMany`) and polymorphic (`MorphToMany`):
  `attach`, `attach_with`, `detach`, `detach_all`, `sync`, `sync_with`,
  `sync_without_detaching`, `toggle`, `update_pivot`, ordered pivots, `keys_for`,
  `pivots_for`, `load_for`, `count_for`, and from the related side `owners_of`,
  `load_owners_of`, `count_owners_of`.
- Filters as conditions: `owned_by`, `not_owned_by`, `owners_with`, `owners_without`,
  `owners_with_all`, `related_of`, `of`, `of_type`, `of_types`.
- For `SeaORM`'s own relations: `count_related`, `count_related_with`, `exists_related`,
  `aggregate_related`, `of_many`, `latest_of_many`, `oldest_of_many`.
- Migration helpers: `schema::morph_columns`, `nullable_morph_columns`, `morph_index`.

[0.1.2]: https://github.com/axvilab/sea-orm-relations-kit/releases/tag/v0.1.2
[0.1.1]: https://github.com/axvilab/sea-orm-relations-kit/releases/tag/v0.1.1
[0.1.0]: https://github.com/axvilab/sea-orm-relations-kit/releases/tag/v0.1.0
