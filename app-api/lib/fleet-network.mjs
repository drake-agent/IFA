// The network pin: reads an iPhone's exit IP and region and decides whether they break its pin. Pausing the job on a
// broken pin is the worker's job.
import { phoneKey } from './ifa-runner.mjs';

/** Check the phone's exit now. `networkChecker` is optional; `registry` keeps the last reading. */
export async function checkDeviceNetwork(dev, stage, { networkChecker, registry, log }) {
  const netCfg = dev?.network;
  if (!netCfg) return { ok: true, skipped: true };

  let info = null;
  if (typeof networkChecker === 'function') {
    info = await networkChecker({ udid: dev.udid, alias: dev.alias, network: netCfg, stage });
  } else if (netCfg.gatewayCheckUrl) {
    const checkUrl = new URL(netCfg.gatewayCheckUrl);
    checkUrl.searchParams.set('udid', dev.udid);
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 5000);
    try {
      // Block redirects to prevent SSRF redirect bypasses
      const resp = await fetch(checkUrl, {
        signal: controller.signal,
        redirect: 'error',
        headers: { 'x-ifa-udid': dev.udid },
      });
      if (!resp.ok) {
        return {
          ok: false,
          code: 'network_gateway_error',
          message: `Gateway check HTTP ${resp.status}`,
        };
      }
      info = await resp.json();
    } catch (err) {
      return {
        ok: false,
        code: 'network_gateway_unreachable',
        message: `Gateway check failed: ${err.message}`,
      };
    } finally {
      clearTimeout(timer);
    }
  } else {
    return { ok: true, skipped: true };
  }

  const ip = info?.ip ? String(info.ip).trim() : null;
  const region = info?.region ? String(info.region).trim() : null;
  if (!ip) {
    return { ok: false, code: 'network_ip_missing', message: 'Network check did not return an IP' };
  }

  dev.lastNetwork = { ip, region, checkedAt: new Date().toISOString() };
  registry.save({ patchFields: new Map([[phoneKey(dev.udid), { lastNetwork: dev.lastNetwork }]]) });
  log(dev.udid, 'network_check', { stage, ip, region });

  if (netCfg.expectedIp && ip !== netCfg.expectedIp) {
    return {
      ok: false,
      code: 'ip_mismatch',
      message: `Expected IP ${netCfg.expectedIp}, got ${ip}`,
      ip,
      region,
    };
  }
  if (netCfg.expectedRegion) {
    if (!region) {
      return {
        ok: false,
        code: 'region_missing',
        message: `Expected region ${netCfg.expectedRegion}, but network check omitted region`,
        ip,
        region: null,
      };
    }
    if (region.toLowerCase() !== netCfg.expectedRegion.toLowerCase()) {
      return {
        ok: false,
        code: 'region_mismatch',
        message: `Expected region ${netCfg.expectedRegion}, got ${region}`,
        ip,
        region,
      };
    }
  }
  return { ok: true, ip, region };
}

/** Why a later check breaks the pin of a session that already has a start IP, as `{ code, message }`, or null. */
export function sessionNetworkFailure({ startIp, region: startRegion }, netCfg, { ok, skipped, ip, code, message }) {
  if (!ok) return { code, message };
  if (skipped) {
    if (netCfg?.expectedIp && startIp && startIp !== netCfg.expectedIp) {
      return { code: 'ip_mismatch', message: `Expected IP ${netCfg.expectedIp}, got ${startIp}` };
    }
    if (netCfg?.expectedRegion && (!startRegion || startRegion.toLowerCase() !== netCfg.expectedRegion.toLowerCase())) {
      return {
        code: startRegion ? 'region_mismatch' : 'region_missing',
        message: `Expected region ${netCfg.expectedRegion}, got ${startRegion || 'none'}`,
      };
    }
  } else if (ip && ip !== startIp) {
    return { code: 'ip_changed_mid_session', message: `IP changed mid-session: ${startIp} -> ${ip}` };
  }
  return null;
}
