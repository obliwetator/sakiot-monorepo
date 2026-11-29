import type { Dispatch, RefObject, SetStateAction } from "react";
import { useCallback, useEffect, useState } from "react";
import { listenForPlaybackShortcuts } from "../playbackShortcuts";
import type { AudioHandle } from "./audioHandle";

const ArrowKeySkip = 5;
const CtrlArrowKeySkip = 30;
const MinDistance = 1;

/** The selected range in seconds: playhead start and end. */
export type StartEnd = [start: number, end: number];

export interface RangeSliderState {
	playing: boolean;
	startEnd: StartEnd;
	setStartEnd: Dispatch<SetStateAction<StartEnd>>;
	durationSec: number;
	handleChange: (values: number[]) => void;
	togglePlay: () => void;
	pinEnd: () => void;
}

export function useRangeSliderState(args: {
	audio: AudioHandle;
	intervalRef: RefObject<number | undefined>;
	trueDuration?: number | null;
	liveStartedAt?: number | null;
}): RangeSliderState {
	const { audio, intervalRef } = args;
	const initialDuration = args.liveStartedAt
		? Math.max(0, (Date.now() - args.liveStartedAt) / 1000)
		: args.trueDuration && Number.isFinite(args.trueDuration)
			? args.trueDuration
			: Number.isFinite(audio.element.duration)
				? audio.element.duration
				: 0;
	const [actualDuration, setActualDuration] = useState(initialDuration);
	const [playing, setPlaying] = useState(false);
	const [startEnd, setStartEnd] = useState<StartEnd>([
		audio.element.currentTime || 0,
		actualDuration,
	]);
	const [rightPinned, setRightPinned] = useState(false);

	useEffect(() => {
		if (args.liveStartedAt) return;
		if (args.trueDuration && Number.isFinite(args.trueDuration)) {
			const nextDuration = args.trueDuration as number;
			setActualDuration(nextDuration);
			if (nextDuration < MinDistance) {
				if (!rightPinned) {
					setStartEnd(() => [0, nextDuration]);
				} else {
					setStartEnd((prev) => [0, Math.min(prev[1], nextDuration)]);
				}
				return;
			}
			if (!rightPinned) {
				setStartEnd((prev) => [
					Math.min(prev[0], Math.max(0, nextDuration - MinDistance)),
					nextDuration,
				]);
			} else {
				setStartEnd((prev) => [
					Math.min(prev[0], Math.max(0, nextDuration - MinDistance)),
					Math.min(prev[1], nextDuration),
				]);
			}
		}
	}, [args.liveStartedAt, args.trueDuration, rightPinned]);

	useEffect(() => {
		if (!args.liveStartedAt) return;
		const startedAt = args.liveStartedAt;
		const tick = () => {
			const dur = (Date.now() - startedAt) / 1000;
			if (dur <= 0) return;
			setActualDuration(dur);
			setStartEnd((prev) => {
				const end = rightPinned ? Math.min(prev[1], dur) : dur;
				const start = Math.min(prev[0], Math.max(0, end - MinDistance));
				return [start, end];
			});
		};
		tick();
		const id = window.setInterval(tick, 250);
		return () => window.clearInterval(id);
	}, [args.liveStartedAt, rightPinned]);

	const stopPlayback = useCallback(() => {
		clearInterval(intervalRef.current);
		intervalRef.current = undefined;
		audio.element.pause();
	}, [audio, intervalRef]);

	const end = startEnd[1];
	const advancePlayhead = useCallback(() => {
		const time = audio.element.currentTime;
		if (time >= end) stopPlayback();
		const next =
			time >= end
				? Math.max(0, end - MinDistance)
				: Math.min(time, actualDuration, end);
		setStartEnd((previous) => [next, previous[1]]);
	}, [actualDuration, audio, end, stopPlayback]);

	useEffect(() => {
		const element = audio.element;
		const onPlay = () => setPlaying(true);
		const onPause = () => setPlaying(false);
		element.addEventListener("play", onPlay);
		element.addEventListener("pause", onPause);
		element.addEventListener("timeupdate", advancePlayhead);
		return () => {
			element.removeEventListener("play", onPlay);
			element.removeEventListener("pause", onPause);
			element.removeEventListener("timeupdate", advancePlayhead);
		};
	}, [audio, advancePlayhead]);

	useEffect(() => {
		const handleArrowKeys = (event: KeyboardEvent): boolean => {
			if (event.key === "ArrowRight") {
				const skip =
					event.ctrlKey || event.metaKey ? CtrlArrowKeySkip : ArrowKeySkip;
				const next = Math.max(
					0,
					Math.min(startEnd[0] + skip, actualDuration, end - MinDistance),
				);
				audio.seek(next);
				setStartEnd([next, end]);
				return true;
			}
			if (event.key === "ArrowLeft") {
				const skip =
					event.ctrlKey || event.metaKey ? CtrlArrowKeySkip : ArrowKeySkip;
				const next = Math.max(startEnd[0] - skip, 0);
				audio.seek(next);
				setStartEnd([next, end]);
				return true;
			}
			return false;
		};
		return listenForPlaybackShortcuts(handleArrowKeys);
	}, [actualDuration, audio, end, startEnd]);

	// The interval is parent-owned (AudioInterface), so nothing else clears it
	// when this component unmounts mid-playback; without this cleanup it would
	// keep firing forever on a detached audio element.
	useEffect(() => {
		if (playing) {
			intervalRef.current = window.setInterval(advancePlayhead, 1000);
		}
		return () => {
			clearInterval(intervalRef.current);
			intervalRef.current = undefined;
		};
	}, [advancePlayhead, intervalRef, playing]);

	const togglePlay = useCallback(() => {
		// React may replay state updaters; media commands belong to the event.
		if (playing) {
			stopPlayback();
			setPlaying(false);
			return;
		}
		setPlaying(true);
		void audio.element.play().catch(() => setPlaying(false));
	}, [audio, playing, stopPlayback]);

	useEffect(() => {
		const handleSpace = (event: KeyboardEvent): boolean => {
			if (event.key !== " " && event.code !== "Space") return false;
			if (!event.repeat) togglePlay();
			return true;
		};
		return listenForPlaybackShortcuts(handleSpace);
	}, [togglePlay]);

	const handleChange = (newValue: number[]) => {
		const [nextStart, nextEnd] = newValue;
		if (nextStart === undefined || nextEnd === undefined) return;
		if (nextStart !== startEnd[0]) {
			const newStart = Math.max(
				0,
				Math.min(nextStart, startEnd[1] - MinDistance),
			);
			audio.seek(newStart);
			setStartEnd([newStart, startEnd[1]]);
		} else {
			const newEnd = Math.min(
				actualDuration,
				Math.max(nextEnd, startEnd[0] + MinDistance),
			);
			const newStart = Math.min(startEnd[0], Math.max(0, newEnd - MinDistance));
			setStartEnd([newStart, newEnd]);
			setRightPinned(true);
		}
	};

	return {
		playing,
		startEnd,
		setStartEnd,
		durationSec: actualDuration,
		handleChange,
		togglePlay,
		pinEnd: () => setRightPinned(true),
	};
}
