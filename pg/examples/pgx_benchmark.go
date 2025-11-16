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
