import { goto } from '$app/navigation';

const TOKEN_KEY = 'gdrive-s3-session';

export function getToken(): string | null {
	try {
		return localStorage.getItem(TOKEN_KEY);
	} catch {
		return null;
	}
}

export function setToken(token: string | null) {
	try {
		if (token) localStorage.setItem(TOKEN_KEY, token);
		else localStorage.removeItem(TOKEN_KEY);
	} catch {
		// Storage can be blocked (private mode); the session then lasts only for this page load.
	}
}

export class ApiError extends Error {
	constructor(
		public status: number,
		message: string
	) {
		super(message);
	}
}

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
	const headers: Record<string, string> = {};
	const token = getToken();
	if (token) headers.authorization = `Bearer ${token}`;
	if (body !== undefined) headers['content-type'] = 'application/json';
	let res: Response;
	try {
		res = await fetch(`/api${path}`, {
			method,
			headers,
			body: body === undefined ? undefined : JSON.stringify(body)
		});
	} catch {
		throw new ApiError(0, 'Cannot reach the server. Is the backend running?');
	}
	if (res.status === 401 && !path.startsWith('/auth/')) {
		setToken(null);
		await goto('/login');
		throw new ApiError(401, 'Session expired, please sign in again.');
	}
	if (!res.ok) {
		let message = `${res.status} ${res.statusText}`;
		try {
			const data = await res.json();
			if (data?.error) message = data.error;
		} catch {
			// non-JSON error body
		}
		throw new ApiError(res.status, message);
	}
	if (res.status === 204 || res.headers.get('content-length') === '0') return undefined as T;
	const text = await res.text();
	return (text ? JSON.parse(text) : undefined) as T;
}

export const api = {
	get: <T>(path: string) => request<T>('GET', path),
	post: <T>(path: string, body?: unknown) => request<T>('POST', path, body ?? {}),
	put: <T>(path: string, body: unknown) => request<T>('PUT', path, body),
	patch: <T>(path: string, body: unknown) => request<T>('PATCH', path, body),
	del: <T = void>(path: string) => request<T>('DELETE', path)
};

// Cloudflare rejects request bodies over 100 MB, so larger files are sent in parts.
const PART_SIZE = 32 * 1024 * 1024;
const MAX_PARTS = 10000;
const PARALLEL_PARTS = 3;
const PART_ATTEMPTS = 5;

function send<T>(
	method: string,
	path: string,
	body: Blob,
	contentType: string,
	signal: AbortSignal,
	onProgress: (loaded: number) => void
): Promise<T> {
	return new Promise<T>((resolve, reject) => {
		if (signal.aborted) return reject(new ApiError(0, 'Upload cancelled'));
		const xhr = new XMLHttpRequest();
		const cancel = () => xhr.abort();
		signal.addEventListener('abort', cancel);
		xhr.open(method, `/api${path}`);
		const token = getToken();
		if (token) xhr.setRequestHeader('authorization', `Bearer ${token}`);
		xhr.setRequestHeader('content-type', contentType);
		xhr.upload.onprogress = (e) => onProgress(e.loaded);
		xhr.onload = () => {
			let data: { error?: string } | undefined;
			try {
				data = JSON.parse(xhr.responseText);
			} catch {
				// non-JSON error body
			}
			if (xhr.status >= 200 && xhr.status < 300) return resolve(data as T);
			reject(new ApiError(xhr.status, data?.error ?? `${xhr.status} ${xhr.statusText}`));
		};
		xhr.onerror = () => reject(new ApiError(0, 'Network error during upload'));
		xhr.onabort = () => reject(new ApiError(0, 'Upload cancelled'));
		xhr.onloadend = () => signal.removeEventListener('abort', cancel);
		xhr.send(body);
	});
}

async function uploadInParts(
	bucket: string,
	key: string,
	file: File,
	ctrl: AbortController,
	onProgress: (fraction: number) => void
) {
	const base = `/buckets/${encodeURIComponent(bucket)}/uploads`;
	const { upload_id } = await api.post<{ upload_id: string }>(base, { key, content_type: file.type });
	const path = `${base}/${upload_id}`;
	const partSize = Math.max(PART_SIZE, Math.ceil(file.size / MAX_PARTS));
	const count = Math.ceil(file.size / partSize);
	const etags = new Array<string>(count);
	const loaded = new Array<number>(count).fill(0);
	const report = (i: number, n: number) => {
		loaded[i] = n;
		onProgress(loaded.reduce((a, b) => a + b, 0) / file.size);
	};

	async function sendPart(i: number) {
		const blob = file.slice(i * partSize, (i + 1) * partSize);
		for (let attempt = 1; ; attempt++) {
			try {
				const res = await send<{ etag: string }>(
					'PUT',
					`${path}?key=${encodeURIComponent(key)}&part=${i + 1}`,
					blob,
					'application/octet-stream',
					ctrl.signal,
					(n) => report(i, Math.min(n, blob.size))
				);
				etags[i] = res.etag;
				return report(i, blob.size);
			} catch (e) {
				const status = (e as ApiError).status;
				const temporary = status === 0 || status === 429 || status >= 500;
				if (ctrl.signal.aborted || !temporary || attempt === PART_ATTEMPTS) throw e;
				report(i, 0);
				await new Promise((r) => setTimeout(r, 1000 * 2 ** (attempt - 1)));
			}
		}
	}

	let next = 0;
	const worker = async () => {
		while (next < count) await sendPart(next++);
	};
	try {
		await Promise.all(Array.from({ length: Math.min(PARALLEL_PARTS, count) }, worker));
		if (ctrl.signal.aborted) throw new ApiError(0, 'Upload cancelled');
		await api.post(path, { key, etags });
	} catch (e) {
		ctrl.abort();
		// The server also discards uploads that stay unfinished, so a failure here is harmless.
		await api.del(path).catch(() => {});
		throw e;
	}
}

export function uploadFile(
	bucket: string,
	key: string,
	file: File,
	onProgress: (fraction: number) => void
): { promise: Promise<void>; abort: () => void } {
	const ctrl = new AbortController();
	const promise =
		file.size > PART_SIZE
			? uploadInParts(bucket, key, file, ctrl, onProgress)
			: send<void>(
					'POST',
					`/buckets/${encodeURIComponent(bucket)}/objects?key=${encodeURIComponent(key)}`,
					file,
					file.type || 'application/octet-stream',
					ctrl.signal,
					(n) => file.size && onProgress(Math.min(1, n / file.size))
				);
	return { promise, abort: () => ctrl.abort() };
}

export type User = {
	id: string;
	email: string;
	name: string;
	role: 'admin' | 'user';
	disabled: boolean;
	created_at: number;
};

export type AuthResponse = {
	token: string;
	expires_in: number;
	user: User;
};

export type Stats = {
	buckets: number;
	objects: number;
	stored_bytes: number;
	accounts: number;
	accounts_enabled: number;
	accounts_with_errors: number;
	capacity_bytes: number;
	used_bytes: number;
	unlimited: boolean;
};

export type Account = {
	id: string;
	kind: 'google' | 'local';
	email: string;
	quota_total: number | null;
	quota_used: number;
	enabled: boolean;
	last_error: string | null;
	quota_checked_at: number;
	created_at: number;
	stored_bytes: number;
	stored_chunks: number;
};

export type Bucket = { name: string; created_at: number; objects: number; size: number };

export type ObjectItem = {
	key: string;
	size: number;
	etag: string;
	content_type: string;
	last_modified: number;
	metadata: Record<string, string>;
};

export type Listing = { prefixes: string[]; objects: ObjectItem[]; truncated: boolean; next: string | null };

export type FolderStats = { prefix: string; files: number; size: number; last_modified: number };

export type AccessKey = { access_key: string; name: string; created_at: number };

export type Settings = {
	oauth_configured: boolean;
	google_client_id: string | null;
	google_client_secret_set: boolean;
	managed_by_env: boolean;
	redirect_uri: string | null;
	s3_endpoint: string;
	region: string;
	local_store_enabled: boolean;
};

export type AdminStats = {
	users: number;
	active_users: number;
	buckets: number;
	objects: number;
	stored_bytes: number;
	accounts: number;
	capacity_bytes: number;
	used_bytes: number;
};

export type AdminUser = {
	id: string;
	email: string;
	name: string;
	role: 'admin' | 'user';
	disabled: boolean;
	created_at: number;
	buckets: number;
	accounts: number;
	access_keys: number;
	stored_bytes: number;
};
