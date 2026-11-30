import { createSlice, type PayloadAction } from "@reduxjs/toolkit";

interface HasSilenceState {
	value: boolean;
	// Bumped whenever the silence-free file is (re)generated. Used as a
	// cache-bust token so the player reloads the new audio in place.
	version: number;
}

const initialState: HasSilenceState = {
	value: false,
	version: 0,
};

const hasSilence = createSlice({
	name: "hasSilence",
	initialState,
	reducers: {
		setHasSilence: (state, action: PayloadAction<boolean>) => {
			state.value = action.payload;
		},
		bumpSilenceVersion: (state) => {
			state.version += 1;
		},
	},
});

export const { setHasSilence, bumpSilenceVersion } = hasSilence.actions;

export default hasSilence.reducer;
