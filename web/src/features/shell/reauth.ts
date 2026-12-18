import { StepUpPrompt } from "./stepUp";

/** Coordinates the in-place sign-in after the session expired: concurrent requests share one prompt and one answer. */
export const reauthPrompt = new StepUpPrompt();
