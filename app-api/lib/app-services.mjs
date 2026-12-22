import { CallQueue } from './queue.mjs';
import { ConfirmationStore } from './confirmations.mjs';
import { createIfaRunner } from './ifa-runner.mjs';
import { PauseController } from './pause.mjs';
import { SomController } from './som-controller.mjs';
import { FleetManager } from './fleet.mjs';
import { createCommandFallback } from './fallback.mjs';

export function createAppServices(options, { http = false } = {}) {
  const runner = options.runner || createIfaRunner(options.ifa);
  const pauseController = options.pauseController || new PauseController();
  const queue = options.queue || new CallQueue({ pauseController });
  const confirmations = options.confirmations || new ConfirmationStore(options.confirmationsOptions);
  const somController =
    options.somController ||
    new SomController({
      runner,
      pauseController,
      ...(options.somOptions || {}),
    });
  const aiFallback = http ? (options.aiFallback !== undefined ? options.aiFallback : createCommandFallback()) : null;
  const defaultVisionHandler =
    typeof aiFallback === 'function'
      ? async ({ udid, step, error, observation }) => {
          const fb = await aiFallback({
            app: 'fleet',
            action: 'vision_recover',
            udid,
            instruction:
              step.visionInstruction ||
              `Recover from screen failure (${error.code}: ${error.message}) so step "${step.id}" can proceed.`,
            observation,
            readOnly: false,
          });
          return fb && fb.ok ? { ok: true, retryStep: fb.retryStep !== false, output: fb.answer } : { ok: false, message: fb?.error?.message };
        }
      : null;
  const fleet =
    options.fleet ||
    new FleetManager({
      runner,
      callQueue: queue,
      pauseController,
      somController,
      visionHandler: defaultVisionHandler,
      ...(options.fleetOptions || {}),
    });
  return { runner, queue, confirmations, pauseController, somController, fleet, aiFallback };
}
