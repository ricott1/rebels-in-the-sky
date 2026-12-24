#[cfg(feature = "relayer")]
use crate::network::network_store_data::NetworkStoreData;
use crate::{
    app_version,
    core::{world::World, ScoutReport, MAX_SKILL},
    game_engine::{game::Game, Tournament, TournamentId},
    types::*,
    ui::{PopupMessage, UiCallback},
};
use anyhow::anyhow;
use directories;
use flate2::{
    read::{GzDecoder, ZlibDecoder},
    write::GzEncoder,
    Compression,
};
use include_dir::{include_dir, Dir};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    thread::JoinHandle,
};

pub static ASSETS_DIR: Dir = include_dir!("$CARGO_MANIFEST_DIR/assets/");
static PERSISTED_WORLD_FILENAME: &str = "world";
static PERSISTED_GAMES_PREFIX: &str = "games/game_";
static PERSISTED_TOURNAMENTS_PREFIX: &str = "tournaments/tournament_";
static LEGACY_PERSISTED_GAMES_PREFIX: &str = "game_";
#[cfg(feature = "relayer")]
static PERSISTED_RELAYER_NETWORK_STORE_DATA_FILENAME: &str = "relayer/network_store_data";
const COMPRESSION_LEVEL: u32 = 5;

fn prefixed_world_filename(store_prefix: &str) -> String {
    format!("{store_prefix}_{PERSISTED_WORLD_FILENAME}")
}

fn save_to_json<T: Serialize>(filename: &str, data: &T) -> AppResult<()> {
    let path = store_path(&format!("{filename}.json.gz"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    write_atomically(&path, &serialize(data)?)
}

fn write_atomically(path: &Path, bytes: &[u8]) -> AppResult<()> {
    let tmp_path = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let result = std::fs::write(&tmp_path, bytes).and_then(|_| std::fs::rename(&tmp_path, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }

    Ok(result?)
}

fn load_from_json<T: for<'a> Deserialize<'a> + Serialize>(filename: &str) -> AppResult<T> {
    // New gzip format
    if let Ok(bytes) = std::fs::read(store_path(&format!("{filename}.json.gz"))?) {
        return deserialize(&bytes);
    }

    // This fallback serves to migrate old zlib compression to the new gz format
    let legacy_zlib = store_path(&format!("{filename}.json.compressed"))?;
    if let Ok(bytes) = std::fs::read(&legacy_zlib) {
        let data: T = deserialize(&bytes)?;
        save_to_json(filename, &data)?; // writes .json.gz
        if let Err(e) = std::fs::remove_file(&legacy_zlib) {
            log::warn!("Failed to delete legacy file {legacy_zlib:?}: {e}");
        }
        return Ok(data);
    }

    // This fallback serves to migrate old files to the new gz format
    let file = std::fs::File::open(store_path(&format!("{filename}.json"))?)?;
    Ok(serde_json::from_reader(file)?)
}

fn compress(bytes: &[u8], level: u32) -> AppResult<Vec<u8>> {
    let mut e = GzEncoder::new(Vec::new(), Compression::new(level));
    e.write_all(bytes)?;
    Ok(e.finish()?)
}

fn decompress(bytes: &[u8]) -> AppResult<Vec<u8>> {
    // gzip magic bytes: 1F 8B
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut d = GzDecoder::new(bytes);
        let mut buf = Vec::new();
        d.read_to_end(&mut buf)?;
        Ok(buf)
    } else {
        // FIXME: remove legacy zlib
        let mut d = ZlibDecoder::new(bytes);
        let mut buf = Vec::new();
        d.read_to_end(&mut buf)?;
        Ok(buf)
    }
}

pub fn serialize<T: Serialize>(value: &T) -> AppResult<Vec<u8>> {
    let bytes = serde_json::to_vec(value)?;
    let compressed = compress(&bytes, COMPRESSION_LEVEL)?;
    Ok(compressed)
}

pub fn deserialize<T: for<'a> Deserialize<'a>>(bytes: &[u8]) -> AppResult<T> {
    let value = decompress(bytes)?;
    let data = serde_json::from_slice::<T>(&value)?;
    Ok(data)
}

fn config_dirs() -> AppResult<PathBuf> {
    // Linux:   /home/alice/.config/rebels
    // Windows: C:\Users\Alice\AppData\Roaming\frittura\rebels
    // macOS:   /Users/Alice/Library/Application Support/org.frittura.rebels
    let dirs = directories::ProjectDirs::from("org", "frittura", "rebels")
        .ok_or_else(|| anyhow!("Failed to get directories"))?;
    let config_dirs = dirs.config_dir().to_path_buf();
    if !config_dirs.exists() {
        std::fs::create_dir_all(&config_dirs)?;
    }
    Ok(config_dirs)
}

pub fn store_path(filename: &str) -> AppResult<PathBuf> {
    let config_dirs = config_dirs()?;
    let path = config_dirs.join(filename);
    Ok(path)
}

pub fn save_world_uncompressed(world: &World, store_prefix: &str) -> AppResult<()> {
    let filename = prefixed_world_filename(store_prefix);
    std::fs::write(
        store_path(&format!("{filename}.json"))?,
        &serde_json::to_string_pretty(&world)?,
    )?;

    Ok(())
}

pub fn save_world(
    world: &World,
    store_prefix: &str,
    with_backup: bool,
    with_uncompressed: bool,
) -> AppResult<()> {
    write_world(
        &world.to_store()?,
        store_prefix,
        with_backup,
        with_uncompressed,
    )
}

/// Returns the size of the saved file once the thread is done.
pub fn save_world_in_background(
    world: &World,
    store_prefix: &str,
) -> AppResult<JoinHandle<AppResult<u64>>> {
    let data = world.to_store()?;
    let store_prefix = store_prefix.to_string();

    Ok(std::thread::spawn(move || {
        write_world(&data, &store_prefix, false, false)?;
        get_world_size(&store_prefix)
    }))
}

fn write_world(
    data: &World,
    store_prefix: &str,
    with_backup: bool,
    with_uncompressed: bool,
) -> AppResult<()> {
    let filename = prefixed_world_filename(store_prefix);
    save_to_json(&filename, data)?;
    if with_backup {
        let backup_filename = format!("{filename}.back");
        save_to_json(&backup_filename, data)?;
    }

    if with_uncompressed {
        std::fs::write(
            store_path(&format!("{filename}.json"))?,
            &serde_json::to_string_pretty(data)?,
        )?;
    }

    Ok(())
}

pub fn load_world(store_prefix: &str) -> AppResult<(World, Vec<UiCallback>)> {
    let mut w = load_from_json::<World>(&prefixed_world_filename(store_prefix))?;
    let w_version = w.app_version;
    w.app_version = app_version();

    let mut callbacks = vec![];

    // Migration passes
    if w_version < [1, 8, 0] {
        // 1. populate players_scouting
        if w.players_scouting.is_empty() {
            for (id, player) in &w.players {
                if player.team == Some(w.own_team_id) {
                    w.players_scouting
                        .insert(*id, ScoutReport::new(*id, MAX_SKILL));
                } else {
                    w.players_scouting
                        .insert(*id, ScoutReport::new(*id, player.reputation));
                }
            }
        }

        for player in w.players.values_mut() {
            // 2. populate players joined_team_on with team creation time
            if player.joined_team_on.is_none() {
                if let Some(team_id) = player.team {
                    let team = w.teams.get_or_err(&team_id)?;
                    player.joined_team_on = Some(team.creation_time);
                }
            }

            // 3. populate player opinions
            if player.opinions.is_empty() {
                player.set_initial_opinions();
            }
        }

        // 4. prompt to name a pre-existing space cove (naming didn't exist before 1.8.0)
        let cove_planet = w
            .get_own_team()
            .ok()
            .and_then(|team| team.space_cove.as_ref())
            .filter(|cove| cove.name.is_empty())
            .and_then(|cove| w.planets.get(&cove.planet_id));
        if let Some(planet) = cove_planet {
            callbacks.push(UiCallback::PushUiPopup {
                popup_message: PopupMessage::SpaceCoveNameDialog {
                    timestamp: Tick::now(),
                    asteroid_name: planet.name.clone(),
                    filename: planet.filename.clone(),
                },
            });
        }
    }

    // Backfill team creation time (field added in 1.5.0) from the save file metadata.
    if w_version < [1, 5, 0] {
        if let Ok(own_team) = w.get_own_team_mut() {
            if own_team.creation_time == Tick::default() {
                let mut creation_time = Tick::now();
                if let Ok(data) = world_file_data(store_prefix) {
                    if let Ok(time) = data.created() {
                        creation_time = Tick::from_system_time(time);
                    }
                }
                own_team.creation_time = creation_time;
            }
        }
    }

    for report in w.players_scouting.values_mut() {
        report.rebuild_caches();
    }

    Ok((w, callbacks))
}

pub fn save_game(game: &Game) -> AppResult<()> {
    save_to_json(&format!("{}{}", PERSISTED_GAMES_PREFIX, game.id), game)?;
    Ok(())
}

pub fn load_game(game_id: &GameId) -> AppResult<Game> {
    // FIXME: remove this code, currently needed for migrating to new folder
    if let Ok(game) = load_from_json::<Game>(&format!("{PERSISTED_GAMES_PREFIX}{game_id}")) {
        log::info!("Found game {game_id}");
        Ok(game)
    } else {
        let game = load_from_json::<Game>(&format!("{LEGACY_PERSISTED_GAMES_PREFIX}{game_id}"))?;
        log::info!("Found legacy game {game_id}");
        save_game(&game)?;
        Ok(game)
    }
}

pub fn save_tournament(tournament: &Tournament) -> AppResult<()> {
    save_to_json(
        &format!("{}{}", PERSISTED_TOURNAMENTS_PREFIX, tournament.id),
        tournament,
    )?;
    Ok(())
}

pub fn load_tournament(tournament_id: &TournamentId) -> AppResult<Tournament> {
    load_from_json::<Tournament>(&format!("{PERSISTED_TOURNAMENTS_PREFIX}{tournament_id}"))
}

#[cfg(feature = "relayer")]
pub fn load_relayer_messages() -> AppResult<Vec<String>> {
    // Load every message in the 'relayer/messages' directory.
    let config_dirs = config_dirs()?;
    let relayer_messages_directory = config_dirs.join("relayer/messages");
    if !relayer_messages_directory.exists() {
        std::fs::create_dir_all(&relayer_messages_directory)?;
        return Ok(vec![]);
    }

    let mut messages = vec![];
    for entry in std::fs::read_dir(&relayer_messages_directory)? {
        let entry = entry?;
        let path = entry.path();
        messages.push(std::fs::read_to_string(&path)?);

        // Remove the file after reading it.
        std::fs::remove_file(path)?;
    }

    Ok(messages)
}

#[cfg(feature = "relayer")]
pub fn save_relayer_network_store_data(
    network_store_data: &NetworkStoreData,
    with_backup: bool,
) -> AppResult<()> {
    save_to_json(
        PERSISTED_RELAYER_NETWORK_STORE_DATA_FILENAME,
        &network_store_data,
    )?;
    if with_backup {
        let backup_filename = format!("{PERSISTED_RELAYER_NETWORK_STORE_DATA_FILENAME}.back");
        save_to_json(&backup_filename, &network_store_data)?;
    }
    Ok(())
}

#[cfg(feature = "relayer")]
pub fn load_relayer_network_store_data() -> AppResult<NetworkStoreData> {
    load_from_json::<NetworkStoreData>(PERSISTED_RELAYER_NETWORK_STORE_DATA_FILENAME)
}

pub fn get_world_size(store_prefix: &str) -> AppResult<u64> {
    let size = world_file_data(store_prefix)?.len();
    Ok(size)
}

pub fn reset_store() -> AppResult<()> {
    let dirs = directories::ProjectDirs::from("org", "frittura", "rebels")
        .ok_or_else(|| anyhow!("Failed to get directories"))?;
    let config_dirs = dirs.config_dir();
    if config_dirs.exists() {
        std::fs::remove_dir_all(config_dirs)?;
    }
    std::fs::create_dir_all(config_dirs)?;
    Ok(())
}

pub fn save_game_exists(store_prefix: &str) -> bool {
    let filename = prefixed_world_filename(store_prefix);

    [
        format!("{filename}.json.gz"),
        format!("{filename}.json.compressed"),
        format!("{filename}.json"),
    ]
    .iter()
    .any(|f| store_path(f).map(|p| p.exists()).unwrap_or(false))
}

pub fn save_data<C: AsRef<[u8]>>(filename: &str, data: &C) -> AppResult<()> {
    std::fs::write(store_path(filename)?, data)?;
    Ok(())
}

pub fn load_data(filename: &str) -> AppResult<Vec<u8>> {
    let bytes = std::fs::read(store_path(filename)?)?;
    Ok(bytes)
}

pub fn world_file_data(store_prefix: &str) -> AppResult<std::fs::Metadata> {
    let filename = prefixed_world_filename(store_prefix);

    let candidates = [
        format!("{filename}.json.gz"),
        format!("{filename}.json.compressed"),
        format!("{filename}.json"),
    ];

    for name in candidates {
        if let Ok(path) = store_path(&name) {
            if let Ok(metadata) = std::fs::metadata(&path) {
                return Ok(metadata);
            }
        }
    }

    Err(anyhow!("No world file found for prefix '{store_prefix}'"))
}

#[cfg(test)]
mod tests {
    use crate::{
        core::{player::Player, team::Team, world::World, MIN_PLAYERS_PER_GAME},
        types::{AppResult, PlayerMap},
    };
    use directories;
    use itertools::Itertools;
    use libp2p::PeerId;
    use std::fs::File;

    #[test]
    fn test_path() {
        let dirs = directories::ProjectDirs::from("org", "frittura", "puma");
        assert!(dirs.is_some());
        let dirs_ok = dirs.unwrap();
        let config_dirs = dirs_ok.config_dir();
        println!("{:?}", config_dirs);
        if !config_dirs.exists() {
            std::fs::create_dir_all(config_dirs).unwrap();
        }
        let path = config_dirs.join("test");
        let file = File::create(path.clone());
        assert!(file.is_ok());
        assert!(path.is_file());
        if config_dirs.exists() {
            std::fs::remove_dir_all(config_dirs).unwrap();
        }
    }

    #[test]
    fn test_store_world() -> AppResult<()> {
        let store_prefix = "test";
        let mut world = World::new(None);
        world.initialize(true)?;
        world.own_team_id = world.teams.keys().collect_vec()[0].clone();
        super::save_world(&world, store_prefix, false, false)?;
        let _ = super::load_world(store_prefix)?;
        Ok(())
    }

    #[test]
    fn test_save_world_in_background() -> AppResult<()> {
        let store_prefix = "test_background";
        let mut world = World::new(None);
        world.initialize(true)?;
        world.own_team_id = world.teams.keys().collect_vec()[0].clone();

        let size = super::save_world_in_background(&world, store_prefix)?
            .join()
            .expect("Save thread should not panic")?;
        assert_eq!(size, super::get_world_size(store_prefix)?);

        let (loaded_world, _) = super::load_world(store_prefix)?;
        assert_eq!(loaded_world.own_team_id, world.own_team_id);

        std::fs::remove_file(super::store_path("test_background_world.json.gz")?)?;
        Ok(())
    }

    #[test]
    fn test_write_atomically() -> AppResult<()> {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir)?;
        let path = dir.join("save.json.gz");

        super::write_atomically(&path, b"old")?;
        super::write_atomically(&path, b"new")?;

        assert_eq!(std::fs::read(&path)?, b"new");
        assert_eq!(std::fs::read_dir(&dir)?.count(), 1);

        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn test_serialize_network_data() -> AppResult<()> {
        use super::{deserialize, serialize};
        use crate::network::types::{NetworkData, NetworkTeam};
        let value = NetworkData::Message {
            timestamp: 0,
            from_peer_id: PeerId::random(),
            author: "Test".to_string(),
            message: "Hello".to_string(),
        };
        let serialized_data = serialize(&value)?;
        let deserialized_data = deserialize(&serialized_data)?;
        assert!(value == deserialized_data);

        let mut team = Team::random(&mut rand::rng());

        let mut players = PlayerMap::new();
        for _ in 0..MIN_PLAYERS_PER_GAME {
            let player = Player::default().randomize(&mut rand::rng());
            team.player_ids.push(player.id);
            players.insert(player.id, player);
        }

        let value = NetworkData::Team {
            timestamp: 0,
            team: NetworkTeam::new(team, players, vec![]),
        };
        let serialized_data = serialize(&value)?;
        println!("Team size: {}", serialized_data.len());

        let deserialized_data = deserialize(&serialized_data)?;
        assert!(value == deserialized_data);
        Ok(())
    }

    #[cfg(feature = "relayer")]
    #[test]
    #[ignore]
    fn test_load_relayer_message() -> AppResult<()> {
        let message = "Hello, world!";
        let config_dirs = super::config_dirs()?;
        let relayer_messages_directory = config_dirs.join("relayer/messages");
        if !relayer_messages_directory.exists() {
            std::fs::create_dir_all(&relayer_messages_directory)?;
        }
        let path = relayer_messages_directory.join("test");
        std::fs::write(&path, message)?;
        let loaded_messages = super::load_relayer_messages()?;
        assert_eq!(loaded_messages, vec![message]);
        Ok(())
    }
}
