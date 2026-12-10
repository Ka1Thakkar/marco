import express from "express";
import { PrismaClient } from "@prisma/client";

const prisma = new PrismaClient();
export const app = express();

async function load(id: string) {
  const order = await prisma.order.findUniqueOrThrow({ where: { id } });
  return order;
}

app.post("/api/orders", async (req, res) => {
  const order = await prisma.order.create({
    data: { status: "pending", total: req.body.total, email: req.body.email },
  });
  res.json(order);
});

app.post("/api/orders/:id/pay", async (req, res) => {
  const order = await load(req.params.id);
  if (order.status !== "pending") return res.status(409).end();
  res.json(await prisma.order.update({ where: { id: order.id }, data: { status: "paid" } }));
});

app.post("/api/orders/:id/ship", async (req, res) => {
  const order = await load(req.params.id);
  if (order.status !== "paid") return res.status(409).end();
  res.json(await prisma.order.update({ where: { id: order.id }, data: { status: "shipped" } }));
});

app.post("/api/orders/:id/deliver", async (req, res) => {
  const order = await load(req.params.id);
  if (order.status !== "shipped") return res.status(409).end();
  res.json(await prisma.order.update({ where: { id: order.id }, data: { status: "delivered" } }));
});

app.post("/api/orders/:id/cancel", async (req, res) => {
  const order = await load(req.params.id);
  if (order.status !== "pending" && order.status !== "paid") return res.status(409).end();
  res.json(await prisma.order.update({ where: { id: order.id }, data: { status: "cancelled" } }));
});

app.post("/api/orders/:id/refund", async (req, res) => {
  const order = await load(req.params.id);
  if (order.status !== "delivered") return res.status(409).end();
  res.json(await prisma.order.update({ where: { id: order.id }, data: { status: "refunded" } }));
});
