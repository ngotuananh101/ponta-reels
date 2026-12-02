import { openComposition } from '@hyperframes/sdk';

const titleId = 'hf-title';

export async function editTitle(html: string, title: string): Promise<string> {
  const composition = await openComposition(html);
  if (!composition.getElement(titleId)) {
    throw new Error(`Composition has no title element with ID ${titleId}`);
  }
  composition.setText(titleId, title);
  return composition.serialize();
}
