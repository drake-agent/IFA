// The status board: what each iPhone is doing now, read from the fleet's data and changing none of it.
import { phoneKey } from './ifa-runner.mjs';

/**
 * Live Fleet Status Board: one row per iPhone showing queue, active progress, and stuck/paused state.
 */
export function fleetStatus({ devices, jobs, deviceQueues, activeJobs, pauseController }) {
  const rows = [];
  const summary = {
    total: 0,
    free: 0,
    running: 0,
    paused: 0,
    offline: 0,
    queuedJobs: 0,
    completedJobs: 0,
  };

  const sorted = Array.from(devices.values()).sort((a, b) => a.alias.localeCompare(b.alias));
  for (const dev of sorted) {
    const key = phoneKey(dev.udid);
    const queueIds = deviceQueues.get(key) || [];
    const activeId = activeJobs.get(key) || null;
    const activeJob = activeId ? jobs.get(activeId) || null : null;
    const pause = pauseController.activePause(dev.udid);

    const devJobs = Array.from(jobs.values()).filter((j) => phoneKey(j.udid) === key);
    const doneCount = devJobs.filter((j) => j.state === 'done').length;
    const lastJob = devJobs.at(-1) || null;

    let state = 'free';
    let detail = 'queue empty';
    if (pause || activeJob?.state === 'paused_stuck') {
      state = 'paused';
      detail = activeJob?.stuckReason || pause?.reason || 'paused';
    } else if (activeJob && activeJob.state === 'running') {
      state = 'running';
      const stepPos = Math.min(activeJob.currentStepIndex + 1, activeJob.workflow.steps.length);
      detail = `job ${stepPos}/${activeJob.workflow.steps.length} (${activeJob.workflow.name})`;
    } else if (!dev.ready) {
      state = 'offline';
      detail = 'not ready';
    } else if (queueIds.length > 0) {
      state = 'running';
      detail = `${queueIds.length} queued`;
    } else if (doneCount > 0 && lastJob?.state === 'done') {
      state = 'free';
      detail = `last ${lastJob.workflow.steps.length}/${lastJob.workflow.steps.length} done`;
    }

    summary.total += 1;
    summary[state] = (summary[state] || 0) + 1;
    summary.queuedJobs += queueIds.length;
    summary.completedJobs += doneCount;

    rows.push({
      alias: dev.alias,
      udid: dev.udid,
      tags: dev.tags || [],
      ready: dev.ready,
      state,
      detail,
      queueDepth: queueIds.length,
      completedCount: doneCount,
      activeJob: activeJob
        ? {
            jobId: activeJob.jobId,
            name: activeJob.workflow.name,
            state: activeJob.state,
            step: `${Math.min(activeJob.currentStepIndex + 1, activeJob.workflow.steps.length)}/${activeJob.workflow.steps.length}`,
            stuckReason: activeJob.stuckReason || null,
            stuckOutcomeUnknown: Boolean(activeJob.stuckOutcomeUnknown),
            screenshotPath: activeJob.stuckScreenshotPath || null,
          }
        : null,
      pause,
      network: dev.network
        ? {
            expectedRegion: dev.network.expectedRegion || null,
            lastIp: dev.lastNetwork?.ip || null,
            lastRegion: dev.lastNetwork?.region || null,
          }
        : null,
    });
  }

  return {
    ok: true,
    timestamp: new Date().toISOString(),
    summary,
    devices: rows,
  };
}
