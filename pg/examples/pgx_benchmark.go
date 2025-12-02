package main

import (
	"context"
	"flag"
	"fmt"
	"os"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgxpool"
)

const (
	poolSize = 10

	sqlByID = "SELECT id, name FROM harbors WHERE id = $1"

	payloadRowsSQL = "SELECT id, name, bio, region, visits, active, ratio, optional_note " +
		"FROM qail_bench_payload " +
		"WHERE id <= $1::int " +
		"ORDER BY id"

	manyParamsParamCount = 32

	pointBatchSize       = 10_000
	pointIterations      = 5
	wideRowsBatchSize    = 100
	wideRowsIterations   = 3
	largeRowsBatchSize   = 20
	largeRowsIterations  = 2
	manyParamsBatchSize  = 5_000
	manyParamsIterations = 5
	aggregateBatchSize   = 2_000
	aggregateIterations  = 3

	fnvOffset = uint64(0xcbf29ce484222325)
	fnvPrime  = uint64(1099511628211)

	benchPayloadTargetRows    = 20_000
	benchManyParamsTargetRows = 512
	benchSetupLockSQL         = "SELECT pg_advisory_lock(60119029)"
	benchSetupUnlockSQL       = "SELECT pg_advisory_unlock(60119029)"
	createBenchPayloadSQL     = "CREATE TABLE IF NOT EXISTS qail_bench_payload (" +
		"id INTEGER PRIMARY KEY, " +
		"name TEXT NOT NULL, " +
		"bio TEXT NOT NULL, " +
		"region TEXT NOT NULL, " +
		"visits INTEGER NOT NULL, " +
		"active BOOLEAN NOT NULL, " +
		"ratio NUMERIC(12, 3) NOT NULL, " +
		"optional_note TEXT NULL" +
		")"
	aggregateSQL = "SELECT " +
		"COALESCE(SUM(visits), 0)::bigint AS sum_visits, " +
		"COALESCE(MAX(visits), 0)::bigint AS max_visits, " +
		"COUNT(*)::bigint AS row_count, " +
		"COALESCE(SUM(CASE WHEN active THEN 1 ELSE 0 END), 0)::bigint AS active_count " +
		"FROM qail_bench_payload " +
		"WHERE id <= $1::int"
)

type preparedCall struct {
	stmt   string
	params [][]byte
}

type resultMode int

const (
	resultModePointRows resultMode = iota
	resultModeScalarInt
	resultModeWideRows
	resultModeAggregateScalars
)

type modeWorkload struct {
	name                    string
	sql                     string
	batchSize               int
	iterations              int
	latencySamples          int
	mode                    resultMode
	requiresBenchPayload    bool
	requiresBenchManyParams bool
}

type statementMode int

const (
	statementModePrepared statementMode = iota
	statementModeUnprepared
)

func parseStatementMode(name string) (statementMode, error) {
	switch name {
	case "", "prepared", "prep":
		return statementModePrepared, nil
	case "unprepared", "uncached", "raw":
		return statementModeUnprepared, nil
	default:
		return statementModePrepared, fmt.Errorf("unknown statement mode %q (expected prepared or unprepared)", name)
	}
}

func (m statementMode) String() string {
	switch m {
	case statementModePrepared:
		return "prepared"
	case statementModeUnprepared:
		return "unprepared"
	default:
		return "unknown"
	}
}

type batchStats struct {
	completed int
	rows      int
	bytes     int
	checksum  uint64
}

func (s *batchStats) add(other batchStats) {
	s.completed += other.completed
	s.rows += other.rows
	s.bytes += other.bytes
	s.checksum += other.checksum
}

type benchmarkResult struct {
	qps        float64
	rowsPerSec float64
	mibPerSec  float64
	hasRows    bool
	hasMiB     bool
	checksum   uint64
}

type latencyResult struct {
	avgMs float64
	p50Ms float64
	p95Ms float64
	p99Ms float64
}

func usage() {
	fmt.Fprintf(os.Stderr, "Usage: pgx_benchmark [--mode strict|once|single|pipeline|pool10|latency] [--workload literal|param|point|wide_rows|large_rows|many_params|aggregate] [--stmt-mode prepared|unprepared] [--plain]\n")
	flag.PrintDefaults()
}

func envOverride(primary, fallback, defaultValue string) string {
	if value := os.Getenv(primary); value != "" {
		return value
	}
	if value := os.Getenv(fallback); value != "" {
		return value
	}
	return defaultValue
}

func benchmarkConnString() string {
	if url := os.Getenv("QAIL_BENCH_DATABASE_URL"); url != "" {
		return url
	}
	if url := os.Getenv("DATABASE_URL"); url != "" {
		return url
	}

	host := envOverride("QAIL_BENCH_HOST", "PGHOST", "127.0.0.1")
	port := envOverride("QAIL_BENCH_PORT", "PGPORT", "5432")
	user := envOverride("QAIL_BENCH_USER", "PGUSER", "orion")
	database := envOverride("QAIL_BENCH_DB", "PGDATABASE", "example_staging")
	password := envOverride("QAIL_BENCH_PASSWORD", "PGPASSWORD", "")
	sslmode := envOverride("QAIL_BENCH_SSLMODE", "PGSSLMODE", "disable")

	parts := []string{
		fmt.Sprintf("host=%s", host),
		fmt.Sprintf("port=%s", port),
		fmt.Sprintf("user=%s", user),
		fmt.Sprintf("dbname=%s", database),
		fmt.Sprintf("sslmode=%s", sslmode),
	}
	if password != "" {
		parts = append(parts, fmt.Sprintf("password=%s", password))
	}
	return strings.Join(parts, " ")
}

func median(values []float64) float64 {
	if len(values) == 0 {
		return 0
	}
	sorted := append([]float64(nil), values...)
	sort.Float64s(sorted)
	mid := len(sorted) / 2
	if len(sorted)%2 == 1 {
		return sorted[mid]
	}
	return (sorted[mid-1] + sorted[mid]) / 2
}

func percentile(values []float64, p float64) float64 {
	if len(values) == 0 {
		return 0
	}
	sorted := append([]float64(nil), values...)
	sort.Float64s(sorted)
	rank := int(float64(len(sorted))*p + 0.999999999)
	if rank < 1 {
		rank = 1
	}
	if rank > len(sorted) {
		rank = len(sorted)
	}
	return sorted[rank-1]
}

func manyParamColumnName(idx int) string {
	return fmt.Sprintf("p%02d", idx+1)
}

func buildManyParamsCreateSQL() string {
	var b strings.Builder
