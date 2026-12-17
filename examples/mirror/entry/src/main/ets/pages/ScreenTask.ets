import { common, wantAgent } from '@kit.AbilityKit'
import { BusinessError } from '@kit.BasicServicesKit'
import { backgroundTaskManager } from '@kit.BackgroundTasksKit'

export class ScreenTask {
  private generation: number = 0
  private running: number = -1
  private owner?: common.UIAbilityContext

  async start(context: common.UIAbilityContext): Promise<string> {
    const attempt = ++this.generation
    try {
      const agent = await wantAgent.getWantAgent({
        wants: [{ bundleName: context.abilityInfo.bundleName, abilityName: context.abilityInfo.name }],
        operationType: wantAgent.OperationType.START_ABILITY,
        requestCode: 307,
        wantAgentFlags: [wantAgent.WantAgentFlags.UPDATE_PRESENT_FLAG]
      })
      if (attempt !== this.generation) return ''
      // HarmonyOS groups screen recording under this mode. No microphone is requested.
      const task = await backgroundTaskManager.startBackgroundRunning(context, ['audioRecording'], agent)
      const id = task.continuousTaskId
      if (id === undefined || attempt !== this.generation) {
        if (id !== undefined) {
          await backgroundTaskManager.stopBackgroundRunning(context, id)
        } else {
          await backgroundTaskManager.stopBackgroundRunning(context)
        }
        return attempt === this.generation ? '全屏共享中，未确认后台任务，切换应用可能断开。' : ''
      }
      this.owner = context
      this.running = id
      return '全屏共享中，可切换应用。请在系统录屏提示处停止。'
    } catch (error) {
      if (attempt !== this.generation) return ''
      return '全屏共享中，后台任务未获准，切换应用可能断开。错误码 ' + (error as BusinessError).code
    }
  }

  async stop(): Promise<void> {
    this.generation++
    const context = this.owner
    const id = this.running
    this.running = -1
    this.owner = undefined
    if (context && id >= 0) {
      try {
        await backgroundTaskManager.stopBackgroundRunning(context, id)
      } catch {
        console.warn('Mirror Lab could not confirm background task cleanup')
      }
    }
  }
}
