import { api, getToken, setToken, type User } from './api.js';

let currentUser = $state<User | null>(null);
let loadingUser = $state(false);

export const auth = {
	get user() {
		return currentUser;
	},
	get loading() {
		return loadingUser;
	},
	setSession(token: string, user: User) {
		setToken(token);
		currentUser = user;
	},
	clear() {
		setToken(null);
		currentUser = null;
	},
	async ensureLoaded(): Promise<User | null> {
		if (!getToken()) {
			currentUser = null;
			return null;
		}
		if (currentUser) return currentUser;
		if (loadingUser) return null;
		loadingUser = true;
		try {
			currentUser = await api.get<User>('/auth/me');
			return currentUser;
		} catch {
			currentUser = null;
			return null;
		} finally {
			loadingUser = false;
		}
	}
};

