import { CallQueue } from './queue.mjs';
import { ConfirmationStore } from './confirmations.mjs';
import { createIfaRunner } from './ifa-runner.mjs';
import { SomController } from './som-controller.mjs';
import { FleetManager } from './fleet.mjs';
import { createCommandFallback } from './fallback.mjs';
import { env } from './settings.mjs';

export function createAppServices(options, { http = false } = {}) {
  const stateDir = options.fleet?.stateDir || options.fleetOptions?.stateDir || env('IFA_FLEET_STATE_DIR');
  const runner = options.runner || options.fleet?.runner || createIfaRunner({ ...options.ifa, stateDir });
  const queue = options.fleet?.callQueue || options.queue || options.fleetOptions?.callQueue ||
    new CallQueue({ pauseController: options.pauseController ?? options.fleetOptions?.pauseController });
  const { pauseController } = queue;
  const confirmations = options.confirmations || new ConfirmationStore(options.confirmationsOptions);
  const somController =
    options.somController ||
    new SomController({ runner, ...options.somOptions, pauseController });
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
          return { ...fb, retryStep: fb?.retryStep !== false, output: fb?.answer };
        }
      : null;
  const fleet =
    options.fleet ||
    new FleetManager({
      runner,
      somController,
      visionHandler: defaultVisionHandler,
      ...options.fleetOptions,
      callQueue: queue,
    });
  return { runner, queue, confirmations, pauseController, somController, fleet, aiFallback };
}
