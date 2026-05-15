-- ============================================================
-- Qail Integration Test Database Bootstrap
-- ============================================================
-- Run once:  psql -h localhost -U orion -f pg/tests/test_setup.sql
--
-- Creates:
--   • Database: qail_test
--   • Roles:    qail (password), qail_user (superuser), qail_app (restricted)
--   • Tables:   operators, users, vessels, orders, agents, destinations, odysseys
--   • RLS:      Multi-tenant filtering on operator_id via app.current_tenant_id
--   • Seed:     2 operators with distinct data counts
-- ============================================================

-- Phase 1: Roles (must be created in any database)
DO $$
BEGIN
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'qail') THEN
    CREATE ROLE qail LOGIN PASSWORD 'qail';
  END IF;
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'qail_user') THEN
    CREATE ROLE qail_user LOGIN SUPERUSER;
  END IF;
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'qail_app') THEN
    CREATE ROLE qail_app LOGIN;
  END IF;
END $$;

-- Phase 2: Database
SELECT pg_terminate_backend(pid)
  FROM pg_stat_activity
 WHERE datname = 'qail_test' AND pid <> pg_backend_pid();

DROP DATABASE IF EXISTS qail_test;
CREATE DATABASE qail_test OWNER orion;

-- Reconnect to the new database
\c qail_test

-- Phase 3: Tables
CREATE TABLE operators (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  name VARCHAR NOT NULL,
  slug VARCHAR NOT NULL UNIQUE,
  is_active BOOLEAN NOT NULL DEFAULT true,
  operator_id UUID, -- self-reference for RLS consistency
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE users (
  id SERIAL PRIMARY KEY,
  name VARCHAR NOT NULL,
  email VARCHAR NOT NULL,
  active BOOLEAN NOT NULL DEFAULT true,
  operator_id UUID REFERENCES operators(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE vessels (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  name VARCHAR NOT NULL,
  slug VARCHAR NOT NULL,
  operator_id UUID NOT NULL REFERENCES operators(id),
  seat_capacity INT NOT NULL DEFAULT 50,
  is_active BOOLEAN NOT NULL DEFAULT true,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE agents (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  name VARCHAR NOT NULL,
  slug VARCHAR NOT NULL UNIQUE,
  operator_id UUID REFERENCES operators(id),
  is_active BOOLEAN NOT NULL DEFAULT true,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE destinations (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  name VARCHAR NOT NULL,
  slug VARCHAR NOT NULL UNIQUE,
  operator_id UUID REFERENCES operators(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE orders (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  status VARCHAR NOT NULL DEFAULT 'Draft',
  total_amount BIGINT NOT NULL DEFAULT 0,
  operator_id UUID NOT NULL REFERENCES operators(id),
  agent_id UUID REFERENCES agents(id),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE odysseys (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  name VARCHAR NOT NULL,
  operator_id UUID NOT NULL REFERENCES operators(id),
  is_active BOOLEAN NOT NULL DEFAULT true,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
