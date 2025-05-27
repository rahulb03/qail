import { describe, it, expect, vi, beforeEach } from 'vitest';
import { QailClient, QailError, SelectBuilder } from './index';

// ─── Mock fetch ─────────────────────────────────────────────────────

function mockFetch(response: unknown, status = 200) {
    return vi.fn().mockResolvedValue({
        ok: status >= 200 && status < 300,
        status,
        json: async () => response,
        text: async () => JSON.stringify(response),
    });
}

function createClient(fetchFn: ReturnType<typeof vi.fn>) {
    return new QailClient({
        url: 'http://localhost:8080',
        token: 'test-jwt-token',
        fetch: fetchFn as unknown as typeof fetch,
    });
}

class MockWebSocket {
    static readonly CONNECTING = 0;
    static readonly OPEN = 1;
    static readonly CLOSING = 2;
    static readonly CLOSED = 3;

    url: string;
    readyState = MockWebSocket.CONNECTING;
    sent: string[] = [];
    closeCalled = false;
    onopen: ((event: Event) => void) | null = null;
    onmessage: ((event: MessageEvent) => void) | null = null;
    onclose: ((event: CloseEvent) => void) | null = null;
    onerror: ((event: Event) => void) | null = null;

    constructor(url: string) {
        this.url = url;
    }

    send(data: string) {
        this.sent.push(data);
    }

    close() {
        this.closeCalled = true;
        this.readyState = MockWebSocket.CLOSED;
        this.onclose?.({} as CloseEvent);
    }

    open() {
        this.readyState = MockWebSocket.OPEN;
        this.onopen?.({} as Event);
    }

    emitMessage(data: string) {
        this.onmessage?.({ data } as MessageEvent);
    }
}

// ─── Tests ──────────────────────────────────────────────────────────

describe('QailClient', () => {
    describe('health', () => {
        it('returns health response', async () => {
            const fetch = mockFetch({ status: 'ok', version: '0.20.1' });
            const client = createClient(fetch);
            const res = await client.health();
            expect(res.status).toBe('ok');
            expect(fetch).toHaveBeenCalledWith(
                'http://localhost:8080/health',
                expect.objectContaining({ method: 'GET' }),
            );
        });
    });

    describe('raw query', () => {
        it('sends DSL to /qail', async () => {
            const fetch = mockFetch({ rows: [{ id: 1, name: 'Alice' }], count: 1, metadata: { request_id: 'test-123' } });
            const client = createClient(fetch);
            const res = await client.query('get users fields id, name limit 10');
            expect(res.rows).toHaveLength(1);
            expect(res.metadata?.request_id).toBe('test-123');
            expect(fetch).toHaveBeenCalledWith(
                'http://localhost:8080/qail',
                expect.objectContaining({
                    method: 'POST',
                    body: 'get users fields id, name limit 10',
                    headers: expect.objectContaining({
                        'Authorization': 'Bearer test-jwt-token',
                        'Content-Type': 'text/plain',
                    }),
                }),
