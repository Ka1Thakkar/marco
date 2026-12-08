import { mutation } from "./_generated/server";
import { v } from "convex/values";

export const request = mutation({
  args: { bookId: v.id("books"), borrower: v.string() },
  handler: async (ctx, args) => {
    return await ctx.db.insert("loans", { bookId: args.bookId, borrower: args.borrower, status: "requested" });
  },
});

export const decide = mutation({
  args: { id: v.id("loans"), approve: v.boolean() },
  handler: async (ctx, args) => {
    const loan = await ctx.db.get(args.id);
    if (!loan || loan.status !== "requested") throw new Error("Only requested loans can be decided");
    await ctx.db.patch(loan._id, { status: args.approve ? "approved" : "declined", dueAt: Date.now() + 14 * 86400000 });
  },
});

export const giveBack = mutation({
  args: { id: v.id("loans") },
  handler: async (ctx, args) => {
    const loan = await ctx.db.get(args.id);
    if (loan?.status === "approved") {
      await ctx.db.patch(loan._id, { status: "returned" });
    }
  },
});

export const addBook = mutation({
  args: { title: v.string() },
  handler: async (ctx, args) => ctx.db.insert("books", { title: args.title, kind: "paper" }),
});
