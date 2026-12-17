import mirror from 'libmirror.so'
import { common } from '@kit.AbilityKit'
import { ScreenTask } from './ScreenTask'
import { display } from '@kit.ArkUI'

@Entry
@Component
struct Index {
  @StorageProp('mirrorWindow') windowId: number = -1
  @StorageProp('mirrorWidth') screenWidth: number = 0
  @StorageProp('mirrorHeight') screenHeight: number = 0
  @StorageLink('mirrorFullScreen') fullScreen: boolean = false
  @State phase: number = 0
  @State code: string = ''
  @State hint: string = '在 Mac 上打开 view.py，然后生成配对码。'
  @State tick: number = 0
  @State quantity: number = 9
  private job: ScreenTask = new ScreenTask()
  private timer: number = -1
  private tickTimer: number = -1

  aboutToAppear(): void {
    this.timer = setInterval(() => {
      const next = mirror.status()
      if (next === this.phase) return
      this.phase = next
      if (next !== 1) this.code = ''
      if (next === 2) {
        this.hint = '全屏共享会显示其他应用和通知。请选择范围，再确认系统提示。'
      } else if (next === 4) {
        this.hint = '仅共享当前窗口。切到后台或改变窗口尺寸将停止。'
        if (this.fullScreen) {
          const context = this.getUIContext().getHostContext() as common.UIAbilityContext
          this.hint = '正在准备后台共享…'
          this.job.start(context).then((hint: string) => {
            if (this.phase === 4 && this.fullScreen && hint.length > 0) {
              this.hint = hint
            }
          })
        }
        this.tickTimer = setInterval(() => { this.tick = (this.tick + 1) % 6000 }, 33)
      } else if (next <= 0) {
        this.reset(next === -2 ? '传输积压，已停止。请重新配对。' :
          next === -3 ? '采集失败，请检查设备支持情况。' :
          next === -1 ? '连接断开或配对超时。' :
          next <= -100 ? '系统已停止共享，状态码 ' + (-100 - next) : '窗口变化，共享已结束。')
      }
    }, 100)
  }

  aboutToDisappear(): void {
    clearInterval(this.timer)
    this.reset('共享已结束。')
  }

  private reset(message: string): void {
    clearInterval(this.tickTimer)
    this.tickTimer = -1
    mirror.stop()
    this.job.stop()
    this.code = ''
    this.phase = 0
    this.fullScreen = false
    this.tick = 0
    this.hint = message
  }

  private act(shareDisplay: boolean = false): void {
    if (this.phase === 0) {
      this.code = mirror.prepare()
      this.phase = this.code.length > 0 ? 1 : 0
      this.hint = this.phase === 1 ? '在 Mac 终端输入下方配对码。90 秒内有效。' : '配对服务启动失败。'
    } else if (this.phase === 2) {
      this.phase = 3
      this.hint = '等待系统授权…'
      let width = this.screenWidth
      let height = this.screenHeight
      if (shareDisplay) {
        try {
          const screen = display.getDefaultDisplaySync()
          width = screen.width
          height = screen.height
        } catch {
          this.reset('无法取得屏幕尺寸，已停止。')
          return
        }
      }
      this.fullScreen = shareDisplay
      if (!mirror.start(this.windowId, width, height, shareDisplay)) {
        this.reset('无法启动采集，已停止。')
      }
    } else {
      this.reset('共享已结束。可以重新配对。')
    }
  }

  build() {
    Scroll() {
      Column({ space: 22 }) {
        Text('HM  /  MIRROR LAB').fontSize(13).letterSpacing(2).fontColor('#69D9BC')
        Text('投屏预览').fontSize(34).fontWeight(FontWeight.Bold).fontColor('#F8FAFC')
        Column({ space: 18 }) {
          Text(this.phase === 4 ? (this.fullScreen ? '正在共享全屏' : '正在共享此窗口') : this.phase === 2 ? '配对成功' :
            this.phase === 3 ? '申请授权' : this.phase === 1 ? '等待配对' : '未连接')
            .fontSize(19).fontWeight(FontWeight.Medium).fontColor('#F8FAFC')
          if (this.phase === 4) {
            Text(this.tick.toString()).fontSize(40).fontFamily('monospace').fontColor('#69D9BC')
            Progress({ value: this.tick % 60, total: 60, type: ProgressType.Linear })
              .color('#69D9BC').backgroundColor('#364759').width('90%')
          }
          Text(this.hint).fontColor('#BCCADC').lineHeight(23).fontSize(15).textAlign(TextAlign.Center)
          if (this.phase === 2) {
            Button('共享全屏').onClick(() => this.act(true)).width('100%').height(48)
              .backgroundColor('#FFCD93').fontColor('#10222C')
          }
          Button(this.phase === 0 ? '生成配对码' : this.phase === 2 ? '共享此窗口' :
            this.phase === 4 ? '停止共享' : '取消')
            .onClick(() => this.act()).width('100%').height(48)
            .backgroundColor(this.phase === 4 ? '#FFB8A9' : '#69D9BC').fontColor('#10222C')
          if (this.phase === 1) {
            Text(this.code).fontSize(18).fontFamily('monospace').fontColor('#69D9BC')
          }
        }.width('100%').padding(22).borderRadius(22).backgroundColor('#192635')
        Row({ space: 12 }) {
          Text('数量 ' + this.quantity.toString()).id('quantity').fontColor('#F8FAFC').fontSize(22).layoutWeight(1)
          Button('加一').id('increment').onClick(() => { this.quantity++ }).backgroundColor('#304960')
          Button('复位').id('reset').onClick(() => { this.quantity = 9 }).backgroundColor('#304960')
        }.width('100%')
        Text('本地调试  ·  无音频  ·  不保存视频').fontColor('#8EA5BF').fontSize(13)
      }.width('100%').constraintSize({ maxWidth: 520 }).padding({ left: 24, right: 24, top: 56, bottom: 42 })
    }.height('100%').width('100%').backgroundColor('#0E1722')
  }
}
