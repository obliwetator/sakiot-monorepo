# Golden fixtures

`tone.ogg` is 5.3 s of a 330 Hz stereo tone, encoded by libopus in 20 ms
packets and 500 ms pages:

    ffmpeg -f lavfi -i "sine=frequency=330:sample_rate=48000:duration=5.3" \
      -ac 2 -c:a libopus -b:a 12k -frame_duration 20 -page_duration 500000 tone.ogg

The rest is what ffmpeg's HLS muxer writes for it with the arguments
`web-server`'s live pipeline used before this crate replaced it
(`ffmpeg_output_args` in `web-server/src/audio/live/pipeline.rs`, removed on
2026-11-30), but as a VOD playlist so it ends:

    ffmpeg -i tone.ogg -c:a copy -map 0:a:0 -f hls -hls_time 2 -hls_list_size 0 \
      -hls_flags independent_segments -hls_playlist_type vod \
      -hls_segment_type fmp4 -hls_fmp4_init_filename init.mp4 \
      -hls_segment_filename seg_%05d.m4s playlist.m3u8

Made with ffmpeg 6.1.1.
