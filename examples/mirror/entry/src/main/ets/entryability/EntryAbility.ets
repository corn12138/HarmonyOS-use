import { UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import mirror from 'libmirror.so'

export default class EntryAbility extends UIAbility {
  onWindowStageCreate(stage: window.WindowStage): void {
    try {
      const win = stage.getMainWindowSync()
      const props = win.getWindowProperties()
      AppStorage.setOrCreate<boolean>('mirrorFullScreen', false)
      AppStorage.setOrCreate<number>('mirrorWindow', props.id)
      AppStorage.setOrCreate<number>('mirrorWidth', props.windowRect.width)
      AppStorage.setOrCreate<number>('mirrorHeight', props.windowRect.height)
      win.on('windowSizeChange', (size: window.Size) => {
        if (size.width === AppStorage.get<number>('mirrorWidth') &&
          size.height === AppStorage.get<number>('mirrorHeight')) return
        if (!AppStorage.get<boolean>('mirrorFullScreen')) mirror.stop()
        AppStorage.set<number>('mirrorWidth', size.width)
        AppStorage.set<number>('mirrorHeight', size.height)
      })
      stage.loadContent('pages/Index')
    } catch {
      mirror.stop()
      console.error("Mirror Lab window unavailable")
    }
  }

  onBackground(): void {
    if (!AppStorage.get<boolean>('mirrorFullScreen') || mirror.status() !== 4) {
      mirror.stop()
    }
  }

  onWindowStageDestroy(): void {
    mirror.stop()
  }
}
