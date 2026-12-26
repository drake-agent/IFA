// The phone registry: which iPhones the fleet manages, their aliases, tags and network rules, kept in devices.json.
import { join } from 'node:path';
import { ensureDir, readJsonSafe, withStateWriteLock, writeJsonAtomic } from './fleet-store.mjs';
import { validateGatewayUrl } from './fleet-workflow.mjs';
import { phoneKey, validateUdid } from './ifa-runner.mjs';

export class FleetRegistry {
  constructor({ stateDir, allowGatewayUrls, allowedGatewayHosts }) {
    this.stateDir = stateDir;
    this.path = join(stateDir, 'devices.json');
    this.allowGatewayUrls = allowGatewayUrls;
    this.allowedGatewayHosts = allowedGatewayHosts;
    /** @type {Map<string, object>} key = udid.toLowerCase() */
    this.devices = new Map();
    this._dirtyKeys = new Set();
    this.syncFromDisk();
  }

  syncFromDisk() {
    const devData = readJsonSafe(this.path, null);
    if (devData && Array.isArray(devData.devices)) {
      for (const d of devData.devices) {
        if (!d?.udid || !validateUdid(d.udid)) continue;
        const k = phoneKey(d.udid);
        if (!this._dirtyKeys.has(k)) this.devices.set(k, d);
      }
    }
  }

  save({ onlyIfMissingKey = null, patchFields = null } = {}) {
    ensureDir(this.stateDir);
    withStateWriteLock(this.path, () => {
      const merged = new Map();
      const disk = readJsonSafe(this.path, null);
      if (disk && Array.isArray(disk.devices)) {
        for (const d of disk.devices) {
          if (d?.udid && validateUdid(d.udid)) merged.set(phoneKey(d.udid), d);
        }
      }
      let dirtyCount = 0;
      if (patchFields) {
        for (const [k, fields] of patchFields) {
          const existing = merged.get(k);
          if (!existing) continue;
          const updated = { ...existing, ...fields };
          merged.set(k, updated);
          this.devices.set(k, updated);
          dirtyCount += 1;
        }
      }
      for (const k of this._dirtyKeys) {
        const d = this.devices.get(k);
        if (!d) continue;
        if (onlyIfMissingKey === k && merged.has(k)) {
          this.devices.set(k, merged.get(k));
          continue;
        }
        merged.set(k, d);
        dirtyCount += 1;
      }
      if (dirtyCount > 0) {
        writeJsonAtomic(this.path, { version: 1, devices: Array.from(merged.values()) });
      }
      this._dirtyKeys.clear();
    });
  }

  /**
   * Register or update a managed iPhone slot (alias, tags, proxy/network rules) and save it.
   * Returns the stored record.
   */
  register(
    { udid, alias = null, tags = [], network = null, ready = true, connection = null, model = null, iosVersion = null } = {},
    { trustedOperator = false, onlyIfMissing = false } = {},
  ) {
    const safeUdid = validateUdid(udid);
    if (!safeUdid) {
      throw Object.assign(new Error('`udid` is required'), { status: 400, code: 'invalid_request' });
    }

    this.syncFromDisk();
    const key = phoneKey(safeUdid);
    const existing = this.devices.get(key);
    let validatedNetwork = null;
    if (network !== null && network !== undefined) {
      if (typeof network !== 'object' || Array.isArray(network)) {
        throw Object.assign(new Error('`network` must be an object'), { status: 400, code: 'invalid_request' });
      }
      validatedNetwork = {
        expectedRegion: network.expectedRegion ? String(network.expectedRegion).trim() : null,
        expectedIp: network.expectedIp ? String(network.expectedIp).trim() : null,
        gatewayCheckUrl:
          network.gatewayCheckUrl === undefined || (!trustedOperator && network.gatewayCheckUrl === null)
            ? (existing?.network?.gatewayCheckUrl ?? null)
            : null,
      };
      if (network.gatewayCheckUrl) {
        if (!trustedOperator && !this.allowGatewayUrls) {
          throw Object.assign(
            new Error(
              'Setting `network.gatewayCheckUrl` via untrusted API is disabled (configure IFA_FLEET_GATEWAY_HOSTS or register locally)',
            ),
            { status: 403, code: 'gateway_url_not_allowed' },
          );
        }
        validatedNetwork.gatewayCheckUrl = validateGatewayUrl(
          network.gatewayCheckUrl,
          trustedOperator ? null : this.allowedGatewayHosts,
        );
      }
    }

    const nextAlias = alias || existing?.alias || `phone-${String(this.devices.size + 1).padStart(2, '0')}`;
    const cleanTags = Array.isArray(tags)
      ? Array.from(new Set(tags.map((t) => String(t).trim()).filter(Boolean)))
      : existing?.tags || [];

    const record = {
      udid: safeUdid,
      alias: String(nextAlias).trim(),
      tags: cleanTags,
      network: network !== null ? validatedNetwork : existing?.network || null,
      connection: connection ?? existing?.connection ?? null,
      model: model ?? existing?.model ?? null,
      iosVersion: iosVersion ?? existing?.iosVersion ?? null,
      ready: ready ?? existing?.ready ?? false,
      lastSeenAt: new Date().toISOString(),
    };
    this.devices.set(key, record);
    this._dirtyKeys.add(key);
    this.save({ onlyIfMissingKey: onlyIfMissing ? key : null });
    return this.devices.get(key) || record;
  }

  /**
   * Merge a discovery result: refresh known phones, hand unknown ones to `registerNew`, and mark phones that were not
   * found as not ready. Returns the found phones as saved.
   */
  applyDiscovery(found, registerNew) {
    this.syncFromDisk();
    const seenKeys = new Set();
    const synced = [];
    const patchFields = new Map();
    const now = new Date().toISOString();
    for (const d of found) {
      if (!d?.udid) continue;
      const key = phoneKey(d.udid);
      seenKeys.add(key);
      if (this.devices.has(key)) {
        const update = {
          ready: d.ready === true,
          connection: d.connection ?? this.devices.get(key)?.connection ?? null,
          model: d.model ?? this.devices.get(key)?.model ?? null,
          iosVersion: d.ios_version ?? this.devices.get(key)?.iosVersion ?? null,
          lastSeenAt: now,
        };
        patchFields.set(key, update);
        synced.push({ ...this.devices.get(key), ...update });
      } else {
        synced.push(
          registerNew(
            {
              udid: d.udid,
              ready: d.ready === true,
              connection: d.connection || null,
              model: d.model || null,
              iosVersion: d.ios_version || null,
            },
            { trustedOperator: true, onlyIfMissing: true },
          ),
        );
      }
    }
    for (const k of this.devices.keys()) {
      if (!seenKeys.has(k)) patchFields.set(k, { ready: false });
    }
    if (patchFields.size > 0) this.save({ patchFields });
    return synced.map((s) => ({ ...(this.devices.get(phoneKey(s.udid)) || s) }));
  }

  /** The registered phone with this UDID or alias, or null. */
  find(ref) {
    const lower = ref.trim().toLowerCase();
    if (this.devices.has(lower)) return this.devices.get(lower);
    for (const dev of this.devices.values()) {
      if (dev.alias.toLowerCase() === lower) return dev;
    }
    return null;
  }
}
