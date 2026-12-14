/** Branch do pipeline é padrão ou lista quando contém *, ?, [ ou vírgula. */
export const hasBranchPattern = (spec: string | null | undefined) => /[*?[,]/.test((spec ?? '').trim());
