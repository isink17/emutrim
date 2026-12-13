require 'yaml'

workflow = YAML.safe_load_file(ARGV.fetch(0))
events = workflow.fetch('on') { workflow.fetch(true) }
pr = events.fetch('pull_request')
raise 'release PRs are not covered' unless pr.fetch('branches').include?('release/**')
raise 'PR path filters can skip release changes' if pr.key?('paths') || pr.key?('paths-ignore')
raise 'PR event filter can skip updates' if pr.key?('types')
job = workflow.fetch('jobs').fetch('verify')
raise 'verification job is conditional' if job.key?('if')
raise 'verification job can ignore errors' if job.key?('continue-on-error')
raise 'verification matrix is not pinned to Ubuntu 24.04' unless job.fetch('strategy').fetch('matrix').fetch('os') == ['ubuntu-24.04']
raise 'verification runner does not use matrix OS' unless job.fetch('runs-on') == '${{ matrix.os }}'
steps = job.fetch('steps')
raise 'release isolation step is missing or conditional' unless steps.any? { |step| step['run'] == './.github/scripts/test-release-workflow-isolation.ps1' && step['shell'] == 'pwsh' && !step.key?('if') && !step.key?('continue-on-error') }
raise 'reachability fixture is missing or conditional' unless steps.any? { |step| step['run'] == 'bash .github/scripts/test-verify-release-candidate.sh' && step['if'] == "runner.os == 'Linux'" && !step.key?('continue-on-error') }
puts 'RELEASE_ISOLATION_CI_REACHABLE'
