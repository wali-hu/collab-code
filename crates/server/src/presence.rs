//! Who is in a room, on this instance and on the others (R11).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;
use uuid::Uuid;

/// An instance that has been silent for this long is gone.
const SILENCE: Duration = Duration::from_secs(30);

/// What others see of a connection. The server fills in everything except the
/// cursor (R12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub conn_id: Uuid,
    pub name: String,
    pub color: String,
    pub avatar_url: Option<String>,
    pub anchor: Option<String>,
    pub head: Option<String>,
}

/// The payload of messages between instances.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Change {
    upsert: Vec<Person>,
    remove: Vec<Uuid>,
}

#[derive(Default)]
pub struct Presence {
    here: HashMap<Uuid, Person>,
    elsewhere: HashMap<Uuid, Instance>,
    /// Connections that changed since the last flush.
    changed_here: HashSet<Uuid>,
    changed_elsewhere: HashSet<Uuid>,
}

struct Instance {
    heard_at: Instant,
    people: HashMap<Uuid, Person>,
}

/// What to send after some changes.
pub struct Flush {
    pub for_clients: Option<String>,
    pub for_instances: Option<Vec<u8>>,
}

impl Presence {
    pub fn enter(&mut self, person: Person) {
        self.changed_here.insert(person.conn_id);
        self.here.insert(person.conn_id, person);
    }

    pub fn leave(&mut self, connection: Uuid) {
        if self.here.remove(&connection).is_some() {
            self.changed_here.insert(connection);
        }
    }

    pub fn move_cursor(&mut self, connection: Uuid, anchor: String, head: String) {
        if let Some(person) = self.here.get_mut(&connection) {
            person.anchor = Some(anchor);
            person.head = Some(head);
            self.changed_here.insert(connection);
        }
    }

    pub fn has_changed(&self) -> bool {
        !self.changed_here.is_empty() || !self.changed_elsewhere.is_empty()
    }

    /// Everyone, for a client that has just come in.
    pub fn for_new_client(&self) -> String {
        let elsewhere = self.elsewhere.values().flat_map(|i| i.people.values());
        let everyone: Vec<_> = self.here.values().chain(elsewhere).collect();
        message(json!(everyone), json!([]))
    }

    /// Everyone on this instance, for the others.
    pub fn everyone_here(&self) -> Vec<u8> {
        encode(&self.here.values().collect::<Vec<_>>())
    }

    pub fn flush(&mut self) -> Flush {
        let here = std::mem::take(&mut self.changed_here);
        let elsewhere = std::mem::take(&mut self.changed_elsewhere);
        let find = |id: &Uuid| {
            let others = || self.elsewhere.values().find_map(|i| i.people.get(id));
            self.here.get(id).or_else(others)
        };
        let split = |ids: &mut dyn Iterator<Item = &Uuid>| {
            let mut change = Change::default();
            for id in ids {
                match find(id) {
                    Some(person) => change.upsert.push(person.clone()),
                    None => change.remove.push(*id),
                }
            }
            change
        };
        let for_instances = (!here.is_empty()).then(|| encode(&split(&mut here.iter())));
        let all = split(&mut here.union(&elsewhere));
        let for_clients = (!all.upsert.is_empty() || !all.remove.is_empty())
            .then(|| message(json!(all.upsert), json!(all.remove)));
        Flush {
            for_clients,
            for_instances,
        }
    }

    /// Takes the complete list of another instance. Returns true if we did not
    /// know that instance.
    pub fn replace_instance(&mut self, id: Uuid, payload: &[u8], now: Instant) -> bool {
        let Ok(people) = serde_json::from_slice::<Vec<Person>>(payload) else {
            return false;
        };
        let new: HashMap<_, _> = people.into_iter().map(|p| (p.conn_id, p)).collect();
        let old = self.elsewhere.remove(&id);
        let is_new = old.is_none();
        let old = old.map(|instance| instance.people).unwrap_or_default();
        let gone = old.keys().filter(|id| !new.contains_key(id));
        let changed = new.iter().filter(|(id, p)| old.get(id) != Some(p));
        self.changed_elsewhere
            .extend(gone.chain(changed.map(|(id, _)| id)));
        let instance = Instance {
            heard_at: now,
            people: new,
        };
        self.elsewhere.insert(id, instance);
        is_new
    }

    /// Takes a change of another instance. Returns true if we did not know that
    /// instance and so need its complete list.
    pub fn change_instance(&mut self, id: Uuid, payload: &[u8], now: Instant) -> bool {
        let Ok(change) = serde_json::from_slice::<Change>(payload) else {
            return false;
        };
        let is_new = !self.elsewhere.contains_key(&id);
        let instance = self.elsewhere.entry(id).or_insert_with(|| Instance {
            heard_at: now,
            people: HashMap::new(),
        });
        instance.heard_at = now;
        for id in change.remove {
            instance.people.remove(&id);
            self.changed_elsewhere.insert(id);
        }
        for person in change.upsert {
            self.changed_elsewhere.insert(person.conn_id);
            instance.people.insert(person.conn_id, person);
        }
        is_new
    }

    /// Removes people on instances that have stopped without a goodbye.
    pub fn forget_silent_instances(&mut self, now: Instant) {
        let changed = &mut self.changed_elsewhere;
        self.elsewhere.retain(|_, instance| {
            let is_alive = now - instance.heard_at < SILENCE;
            if !is_alive {
                changed.extend(instance.people.keys());
            }
            is_alive
        });
    }
}

fn message(upsert: Value, remove: Value) -> String {
    json!({"t": "presence", "upsert": upsert, "remove": remove}).to_string()
}

fn encode(value: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("people can be written as JSON")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(id: u128) -> Person {
        Person {
            conn_id: Uuid::from_u128(id),
            name: format!("person {id}"),
            color: "#000000".into(),
            avatar_url: None,
            anchor: None,
            head: None,
        }
    }

    #[test]
    fn instances_agree_about_who_is_online() {
        let (mut a, mut b) = (Presence::default(), Presence::default());
        let id = Uuid::from_u128(100);
        let now = Instant::now();
        a.enter(person(1));
        a.enter(person(2));
        let change = a.flush().for_instances.unwrap();
        assert!(b.change_instance(id, &change, now), "unknown until now");
        a.leave(Uuid::from_u128(1));
        a.move_cursor(Uuid::from_u128(2), "a".into(), "h".into());
        let change = a.flush().for_instances.unwrap();
        assert!(!b.change_instance(id, &change, now));
        assert_eq!(b.elsewhere[&id].people, a.here);
        let told = b.flush();
        assert!(told.for_instances.is_none(), "not our own news");
        assert!(told.for_clients.unwrap().contains(r#""anchor":"a""#));

        // A complete list that says nothing new is not passed on.
        assert!(!b.replace_instance(id, &a.everyone_here(), now));
        assert!(!b.has_changed());
        b.forget_silent_instances(now + SILENCE);
        let told: Value = serde_json::from_str(&b.flush().for_clients.unwrap()).unwrap();
        assert_eq!(told["remove"], json!([Uuid::from_u128(2)]));
    }
}
