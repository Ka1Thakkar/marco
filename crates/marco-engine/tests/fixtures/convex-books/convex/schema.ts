import { defineSchema, defineTable } from "convex/server";
import { v } from "convex/values";

export const loanStatus = v.union(v.literal("requested"), v.literal("approved"), v.literal("returned"), v.literal("declined"), v.literal("lost"));

export default defineSchema({
  loans: defineTable({
    bookId: v.id("books"),
    borrower: v.string(),
    status: loanStatus,
    dueAt: v.optional(v.number()),
  }),
  books: defineTable({
    title: v.string(),
    kind: v.union(v.literal("paper"), v.literal("ebook")),
  }),
});
