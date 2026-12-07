mod bot_deafen;
pub mod listing;
pub mod live;
pub mod paths;
pub mod peaks;
pub mod reaper;
pub mod sessions;
pub mod types;
pub mod util;

pub use listing::{get_current_month_permission, get_live_stems, get_session_listing_entry};
pub use live::LiveIndexes;
pub use paths::{
    NO_SILENCE_PREFIX, clips_path, no_silence_recording_path, recording_path, waveform_path,
};
pub use peaks::{get_clip_waveform_data, get_waveform_data};
pub use reaper::spawn_cache_reaper;
pub use sessions::{
    ChannelMixGenerationSettings, ChannelMixMediaQuery, ChannelMixParticipant,
    ChannelMixParticipantSettings, ChannelMixReason, ChannelMixResponse, ChannelMixSourceSegment,
    ChannelMixStatus, ChannelMixTrack, GenerateChannelMixBody, create_session_clip,
    download_session, generate_session_channel_mix, get_session_channel_mix,
    get_session_channel_mix_media, get_session_events, get_session_manifest, get_session_segment,
    get_session_silence_free, get_session_silence_free_waveform,
    get_session_silence_removal_status, get_session_waveform,
    rebuild_session_silence_free_waveform, rebuild_session_waveform, remove_session_silence,
    session_live_playlist, session_live_segment,
};
pub use types::{StartEnd, WaveformProgressContainer};

/// Register all recording, session, waveform, and live-HLS routes.
pub fn configure(cfg: &mut actix_web::web::ServiceConfig) {
    cfg.service(get_live_stems)
        .service(get_session_listing_entry)
        .service(get_current_month_permission)
        .service(get_clip_waveform_data)
        .service(get_session_manifest)
        .service(get_session_events)
        .service(get_session_channel_mix)
        .service(generate_session_channel_mix)
        .service(get_session_channel_mix_media)
        .service(get_session_waveform)
        .service(rebuild_session_waveform)
        .service(download_session)
        .service(create_session_clip)
        .service(get_session_silence_removal_status)
        .service(remove_session_silence)
        .service(get_session_silence_free)
        .service(get_session_silence_free_waveform)
        .service(rebuild_session_silence_free_waveform)
        .service(session_live_playlist)
        .service(session_live_segment)
        .service(get_session_segment)
        .service(get_waveform_data);
}
