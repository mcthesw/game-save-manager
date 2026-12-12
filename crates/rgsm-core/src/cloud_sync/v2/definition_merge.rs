//! Only values that come from the reviewed definitions can be selected.
use crate::backup::SaveUnitType;
use crate::config::{SharedGame, SharedSaveUnit, SharedSaveUnitSource};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type, utoipa::ToSchema)]
pub struct DefinitionChoice {
    pub key: String,
    pub local: Option<String>,
    pub remote: Option<String>,
    pub prefer_local: Option<bool>,
}

fn unit_type_label(kind: &SaveUnitType) -> String {
    match kind {
        SaveUnitType::File => rust_i18n::t!("save_location_drawer.type_file"),
        SaveUnitType::Folder => rust_i18n::t!("save_location_drawer.type_folder"),
        SaveUnitType::WinRegistry => rust_i18n::t!("save_location_drawer.type_registry"),
    }
    .into_owned()
}

fn describe(unit: &SharedSaveUnit) -> String {
    match &unit.source {
        SharedSaveUnitSource::Concrete { unit_type } => unit_type_label(unit_type),
        SharedSaveUnitSource::ManifestPattern {
            pattern,
            expected_type,
            constraints,
        } => {
            let mut parts = vec![pattern.raw().to_owned()];
            if let Some(kind) = expected_type {
                parts.push(unit_type_label(kind));
            }
            parts.extend(constraints.alternatives.iter().map(|condition| {
                let mut tags = vec![];
                if let Some(os) = &condition.os {
                    tags.push(format!("{os:?}"));
                }
                if let Some(store) = &condition.store {
                    tags.push(format!("{store:?}"));
                }
                tags.join(" + ")
            }));
            parts.join(" · ")
        }
    }
}

fn rule(game: &SharedGame, id: u32) -> Option<&SharedSaveUnit> {
    game.save_units.iter().find(|unit| unit.id == id)
}

fn suggestion<T: PartialEq>(base: Option<&T>, local: &T, remote: &T) -> Option<bool> {
    match base {
        Some(value) if value == remote => Some(true),
        Some(value) if value == local => Some(false),
        _ => None,
    }
}

pub fn preview(
    base: Option<&SharedGame>,
    local: &SharedGame,
    remote: &SharedGame,
) -> Vec<DefinitionChoice> {
    let mut rows = vec![];
    if local.name != remote.name {
        rows.push(DefinitionChoice {
            key: "name".into(),
            local: Some(local.name.clone()),
            remote: Some(remote.name.clone()),
            prefer_local: suggestion(base.map(|g| &g.name), &local.name, &remote.name),
        });
    }
    if local.ludusavi_meta != remote.ludusavi_meta {
        let describe = |game: &SharedGame| {
            game.ludusavi_meta.as_ref().map(|m| {
                m.install_dirs
                    .iter()
                    .cloned()
                    .chain(m.store_game_ids.iter().map(|id| id.id.clone()))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
        };
        rows.push(DefinitionChoice {
            key: "recognition".into(),
            local: describe(local),
            remote: describe(remote),
            prefer_local: suggestion(
                base.map(|g| &g.ludusavi_meta),
                &local.ludusavi_meta,
                &remote.ludusavi_meta,
            ),
        });
    }
    let ids = local
        .save_units
        .iter()
        .chain(&remote.save_units)
        .map(|u| u.id)
        .collect::<BTreeSet<_>>();
    for id in ids {
        let l = rule(local, id);
        let r = rule(remote, id);
        if l != r {
            rows.push(DefinitionChoice {
                key: id.to_string(),
                local: l.map(describe),
                remote: r.map(describe),
                prefer_local: suggestion(base.map(|g| rule(g, id)).as_ref(), &l, &r),
            });
        }
    }
    rows
}

pub fn apply(
    local: &SharedGame,
    remote: &SharedGame,
    choices: &BTreeMap<String, bool>,
) -> Option<SharedGame> {
    let rows = preview(None, local, remote);
    if choices.len() != rows.len() {
        return None;
    }
    let mut result = remote.clone();
    for row in rows {
        if !*choices.get(&row.key)? {
            continue;
        }
        match row.key.as_str() {
            "name" => result.name.clone_from(&local.name),
            "recognition" => result.ludusavi_meta.clone_from(&local.ludusavi_meta),
            key => {
                let id = key.parse().ok()?;
                match (
                    rule(local, id),
                    result.save_units.iter_mut().find(|u| u.id == id),
                ) {
                    (Some(unit), Some(old)) => old.clone_from(unit),
                    (Some(unit), None) => result.save_units.push(unit.clone()),
                    (None, _) => result.save_units.retain(|u| u.id != id),
                }
            }
        }
    }
    result.next_save_unit_id = result.next_save_unit_id.max(local.next_save_unit_id);
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> SharedGame {
        SharedGame {
            name: "Base".into(),
            storage_key: "abc".into(),
            save_units: vec![],
            next_save_unit_id: 1,
            ludusavi_meta: None,
            snapshot_retention: None,
        }
    }
    #[test]
    fn registry_rule_uses_the_same_label_as_the_save_location_editor() {
        let unit = SharedSaveUnit {
            id: 1,
            source: SharedSaveUnitSource::Concrete {
                unit_type: SaveUnitType::WinRegistry,
            },
        };
        assert_eq!(
            describe(&unit),
            rust_i18n::t!("save_location_drawer.type_registry")
        );
    }

    #[test]
    fn independent_changes_are_suggested_but_require_a_complete_choice() {
        let base = sample();
        let mut local = base.clone();
        local.name = "New".into();
        let mut remote = base.clone();
        remote.save_units.push(SharedSaveUnit {
            id: 1,
            source: SharedSaveUnitSource::Concrete {
                unit_type: SaveUnitType::File,
            },
        });
        remote.next_save_unit_id = 2;
        let rows = preview(Some(&base), &local, &remote);
        let choices = rows
            .into_iter()
            .map(|r| (r.key, r.prefer_local.unwrap()))
            .collect();
        assert!(apply(&local, &remote, &BTreeMap::new()).is_none());
        let merged = apply(&local, &remote, &choices).unwrap();
        assert_eq!(merged.name, "New");
        assert_eq!(merged.save_units, remote.save_units);
        let mut changed = remote.clone();
        changed.save_units[0].source = SharedSaveUnitSource::Concrete {
            unit_type: SaveUnitType::Folder,
        };
        assert_eq!(
            preview(Some(&remote), &base, &changed)[0].prefer_local,
            None
        );
        assert_eq!(
            preview(Some(&base), &remote, &changed)[0].prefer_local,
            None
        );
    }
}
