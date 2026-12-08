import { createAsyncThunk, createSlice } from "@reduxjs/toolkit";

export interface BooksState {
  status: "idle" | "loading" | "ready" | "failed";
  items: string[];
}

const initialState: BooksState = { status: "idle", items: [] };

export const fetchBooks = createAsyncThunk("books/fetch", async () => [] as string[]);

export const booksSlice = createSlice({
  name: "books",
  initialState,
  reducers: {
    cleared(state) {
      state.status = "idle";
      state.items = [];
    },
  },
  extraReducers: (builder) => {
    builder
      .addCase(fetchBooks.pending, (state) => {
        state.status = "loading";
      })
      .addCase(fetchBooks.fulfilled, (state, action) => {
        state.status = "ready";
        state.items = action.payload;
      })
      .addCase(fetchBooks.rejected, (state) => {
        state.status = "failed";
      });
  },
});
