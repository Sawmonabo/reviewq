/** Where the drawer stands in reading the run and session the address asks for. */
export type SessionSelection = {
  /** Why the requested run or session could not be read. */
  readonly error: string | undefined;
  readonly pending: boolean;
  readonly unavailable: boolean;
};
